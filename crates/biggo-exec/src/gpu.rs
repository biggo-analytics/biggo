//! Opportunistic exact integer filters and reductions. Only a closed set of pure expressions
//! can reach WGSL. Use the ordinary CPU implementation for everything else.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use arrow::array::{Array, BooleanArray, Int64Array, RecordBatch};
use arrow::buffer::BooleanBuffer;
use biggo_plan::{BinaryOp, DataType, Expr, ExprKind, Scalar};
use wgpu::util::DeviceExt;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Off,
    Auto,
    On,
    Software,
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("BIGGO_GPU").as_deref() {
        Ok("on") => Mode::On,
        Ok("software") => Mode::Software,
        Ok("auto") | Err(std::env::VarError::NotPresent) => Mode::Auto,
        _ => Mode::Off,
    })
}

static DEVICES: OnceLock<Vec<Worker>> = OnceLock::new();
static DISPATCHES: AtomicUsize = AtomicUsize::new(0);
static ROWS: AtomicUsize = AtomicUsize::new(0);

struct Worker {
    name: String,
    failed: Arc<AtomicBool>,
    state: Mutex<Compute>,
}

fn devices() -> &'static [Worker] {
    DEVICES.get_or_init(|| {
        if mode() == Mode::Off
            || !cfg!(target_endian = "little")
            || wgpu::Instance::enabled_backend_features().is_empty()
        {
            return vec![];
        }
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        });
        let mut adapters = instance.enumerate_adapters(wgpu::Backends::PRIMARY);
        adapters.sort_by_key(|a| a.get_info().device_type != wgpu::DeviceType::DiscreteGpu);
        adapters
            .into_iter()
            .filter_map(|a| {
                let info = a.get_info();
                let software = info.device_type == wgpu::DeviceType::Cpu;
                if software != (mode() == Mode::Software)
                    || info.device_type == wgpu::DeviceType::Other
                {
                    return None;
                }
                let (device, queue) =
                    pollster::block_on(a.request_device(&wgpu::DeviceDescriptor::default()))
                        .ok()?;
                let failed = Arc::new(AtomicBool::new(false));
                let lost = failed.clone();
                device.set_device_lost_callback(move |_, _| lost.store(true, Relaxed));
                let errors = failed.clone();
                device.on_uncaptured_error(Box::new(move |_| errors.store(true, Relaxed)));
                Some(Worker {
                    name: format!("{} ({:?}, {:?})", info.name, info.backend, info.device_type),
                    failed,
                    state: Mutex::new(Compute {
                        device,
                        queue,
                        cache: Vec::new(),
                    }),
                })
            })
            .collect()
    })
}

/// Enumerate only on an explicit diagnostic or a large enough eligible expression.
pub fn description(probe: bool) -> String {
    if mode() == Mode::Off {
        return "disabled".into();
    }
    if !probe && DEVICES.get().is_none() {
        return "CPU only (no GPU dispatch requested)".into();
    }
    let devices = devices()
        .iter()
        .filter(|w| !w.failed.load(Relaxed))
        .map(|w| w.name.as_str())
        .collect::<Vec<_>>();
    if devices.is_empty() {
        return "no usable adapter, using CPU".into();
    }
    let mut result = devices.join(", ");
    if !probe {
        result.push_str(&format!(
            ", {} dispatches, {} rows",
            DISPATCHES.load(Relaxed),
            ROWS.load(Relaxed)
        ));
    }
    result
}

struct Compute {
    device: wgpu::Device,
    queue: wgpu::Queue,
    cache: Vec<(String, wgpu::ComputePipeline)>,
}

impl Compute {
    fn execute<R>(
        &mut self,
        code: &str,
        data: &[i64],
        rows: usize,
        words: usize,
        consume: impl FnOnce(&[u32]) -> R,
    ) -> Option<R> {
        let device = &self.device;
        let pipeline = if let Some((_, p)) = self.cache.iter().find(|(s, _)| s == code) {
            p
        } else {
            let source = match code {
                "0u" | "1u" | "2u" => include_str!("reduce.wgsl").replace("OPERATION", code),
                _ => include_str!("predicate.wgsl").replace("PREDICATE", code),
            };
            device.push_error_scope(wgpu::ErrorFilter::Validation);
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: None,
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
            let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: None,
                layout: None,
                module: &shader,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            });
            if pollster::block_on(device.pop_error_scope()).is_some() {
                return None;
            }
            if self.cache.len() == 16 {
                self.cache.remove(0);
            }
            self.cache.push((code.to_owned(), pipeline));
            &self.cache.last()?.1
        };
        let values = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(data),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let size = (words * 4) as u64;
        let buffer = |usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let flags = buffer(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
        let read = buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: values.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: flags.as_entire_binding(),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups((rows as u32).div_ceil(128), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&flags, 0, &read, 0, size);
        let submission = self.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        read.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device
            .poll(wgpu::PollType::WaitForSubmissionIndex(submission))
            .ok()?;
        rx.recv().ok()?.ok()?;
        let view = read.slice(..).get_mapped_range();
        Some(consume(bytemuck::cast_slice(&view)))
    }
}

// All interpolated text consists of fixed operators and integer offsets.
// Literals are data, never source. Keep the shader reusable across batches.
#[derive(Default)]
struct Predicate<'a> {
    columns: Vec<&'a [i64]>,
    constants: Vec<i64>,
    terms: usize,
    nodes: usize,
}
impl<'a> Predicate<'a> {
    fn value(&mut self, e: &Expr, batch: &'a RecordBatch) -> Option<String> {
        if e.ty.dtype != DataType::Int {
            return None;
        }
        match &e.kind {
            ExprKind::Column(name) => {
                let col = batch
                    .column_by_name(name)?
                    .as_any()
                    .downcast_ref::<Int64Array>()?;
                if col.null_count() != 0 {
                    return None;
                }
                let values = col.values().as_ref();
                let slot = self
                    .columns
                    .iter()
                    .position(|c| std::ptr::eq(*c, values))
                    .unwrap_or_else(|| {
                        self.columns.push(values);
                        self.columns.len() - 1
                    });
                Some(format!("input_data[PREFIXu + rows * {slot}u + row]"))
            }
            ExprKind::Literal(Scalar::Int(i)) => {
                let slot = self.constants.len();
                self.constants.push(*i);
                Some(format!("input_data[{slot}u]"))
            }
            _ => None,
        }
    }
    fn emit(&mut self, e: &Expr, batch: &'a RecordBatch) -> Option<String> {
        use BinaryOp::*;
        self.nodes += 1;
        if self.nodes > 64 {
            return None;
        }
        match &e.kind {
            ExprKind::Not(expr) => Some(format!("(!{})", self.emit(expr, batch)?)),
            ExprKind::Binary(op @ (And | Or), l, r) => {
                let op = if *op == And { "&&" } else { "||" };
                Some(format!(
                    "({} {op} {})",
                    self.emit(l, batch)?,
                    self.emit(r, batch)?
                ))
            }
            ExprKind::Binary(In, l, r) => {
                let left = self.value(l, batch)?;
                let ExprKind::Literal(Scalar::List(items)) = &r.kind else {
                    return None;
                };
                if items.is_empty() || self.constants.len() + items.len() > 262144 {
                    return None;
                }
                let start = self.constants.len();
                for item in items.iter() {
                    let Scalar::Int(i) = item else {
                        return None;
                    };
                    self.constants.push(*i);
                }
                self.constants[start..].sort_unstable();
                self.terms += if items.len() >= 256 { 5 } else { 1 };
                Some(format!(
                    "contains_key({left},{start}u,{}u)",
                    self.constants.len()
                ))
            }
            ExprKind::Binary(op, l, r) if op.is_comparison() => {
                let l = self.value(l, batch)?;
                let r = self.value(r, batch)?;
                self.terms += 1;
                Some(match op {
                    Eq => format!("all({l} == {r})"),
                    Ne => format!("any({l} != {r})"),
                    Lt => format!("less({l},{r})"),
                    Gt => format!("less({r},{l})"),
                    Le => format!("(!less({r},{l}))"),
                    Ge => format!("(!less({l},{r}))"),
                    _ => return None,
                })
            }
            _ => None,
        }
    }
}

pub(crate) fn evaluate(e: &Expr, batch: &RecordBatch) -> Option<BooleanArray> {
    let rows = batch.num_rows();
    let mode = mode();
    if mode == Mode::Off || rows == 0 || rows > 1 << 20 || e.ty.dtype != DataType::Bool {
        return None;
    }
    if mode == Mode::Auto
        && (rows < 8192
            || !matches!(
                e.kind,
                ExprKind::Binary(BinaryOp::And | BinaryOp::Or | BinaryOp::In, _, _)
            ))
    {
        return None;
    }
    if DEVICES.get().is_some_and(Vec::is_empty) {
        return None;
    }
    let mut predicate = Predicate::default();
    let code = predicate.emit(e, batch)?;
    if predicate.columns.is_empty()
        || predicate.columns.len() > 8
        || (mode == Mode::Auto && predicate.terms < 5)
    {
        return None;
    }
    let code = code.replace("PREFIX", &predicate.constants.len().to_string());
    dispatch(rows, |compute| {
        let mut data = predicate.constants;
        data.reserve(rows * predicate.columns.len());
        for column in predicate.columns {
            data.extend_from_slice(column);
        }
        compute.execute(&code, &data, rows, rows, |flags| {
            BooleanArray::new(BooleanBuffer::collect_bool(rows, |i| flags[i] != 0), None)
        })
    })
}

fn dispatch<R>(rows: usize, run: impl FnOnce(&mut Compute) -> Option<R>) -> Option<R> {
    for worker in devices() {
        if worker.failed.load(Relaxed) {
            continue;
        }
        // If the device is busy, a Rayon worker can still run this batch on the CPU.
        let Ok(mut compute) = worker.state.try_lock() else {
            continue;
        };
        let output = run(&mut compute);
        if worker.failed.load(Relaxed) || output.is_none() {
            worker.failed.store(true, Relaxed);
            return None;
        }
        DISPATCHES.fetch_add(1, Relaxed);
        ROWS.fetch_add(rows, Relaxed);
        return output;
    }
    None
}

#[derive(Clone, Copy)]
pub(crate) enum Reduction {
    Sum,
    Min,
    Max,
}

pub(crate) fn reduce(values: &Int64Array, op: Reduction) -> Option<i128> {
    let rows = values.len();
    // Typical small reductions take less time on a CPU than copying the data.
    if rows == 0
        || rows > 1 << 20
        || values.null_count() != 0
        || mode() == Mode::Off
        || (mode() == Mode::Auto && rows < 131072)
    {
        return None;
    }
    let code = match op {
        Reduction::Sum => "0u",
        Reduction::Min => "1u",
        Reduction::Max => "2u",
    };
    dispatch(rows, |compute| {
        compute.execute(
            code,
            values.values(),
            rows,
            4 * rows.div_ceil(128),
            |words| {
                let partials = words.as_chunks::<4>().0.iter().map(|w| {
                    let lo = i128::from(w[0]) + (i128::from(w[1]) << 32);
                    lo + (i128::from(w[2] as i32) << 64)
                });
                match op {
                    Reduction::Sum => partials.sum(),
                    Reduction::Min => partials.min().unwrap(),
                    Reduction::Max => partials.max().unwrap(),
                }
            },
        )
    })
}
