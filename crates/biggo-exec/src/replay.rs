//! Keep complete, identical file scans for the duration of one execution.
//! Readers that stop early, fail, or exceed their share publish nothing.
use std::path::Path;
use std::sync::{Arc, OnceLock};

use arrow::array::RecordBatch;
use biggo_plan::{Format, Plan, Scan, source::STANDARD};

use crate::{BatchIter, Result, scan};

#[derive(Default)]
pub(crate) struct Cache {
    copies: Vec<Slot>,
    allowance: usize,
}

struct Slot {
    scan: Scan,
    rows: Arc<OnceLock<Vec<RecordBatch>>>,
}

fn same(a: &Scan, b: &Scan) -> bool {
    a.path == b.path
        && a.display_path == b.display_path
        && a.format == b.format
        && a.csv == b.csv
        && a.read == b.read
        && a.schema == b.schema
        && a.declared == b.declared
        && a.filters == b.filters
        && a.limit == b.limit
        && a.counted == b.counted
}

impl Cache {
    pub fn new(plan: &Plan) -> Arc<Self> {
        fn visit<'a>(plan: &'a Plan, seen: &mut Vec<(&'a Scan, bool)>) {
            if let Plan::Scan(scan) = plan
                && matches!(scan.format, Format::Csv | Format::Json | Format::Parquet)
                && !scan.read.lenient
                && scan.path != Path::new(STANDARD)
            {
                if let Some((_, twice)) = seen.iter_mut().find(|(first, _)| same(first, scan)) {
                    *twice = true;
                } else if seen.len() < 128 {
                    seen.push((scan, false));
                }
            }
            for child in plan.inputs() {
                visit(child, seen);
            }
        }
        let budget = crate::spill::limit()
            .ok()
            .flatten()
            .map_or(32 << 20, |n| (n / 8).min(32 << 20));
        let mut seen = Vec::new();
        visit(plan, &mut seen);
        let copies: Vec<_> = seen
            .into_iter()
            .filter(|(_, again)| *again)
            .map(|(scan, _)| Slot {
                scan: scan.clone(),
                rows: Arc::default(),
            })
            .collect();
        Arc::new(Self {
            allowance: budget / copies.len().max(1),
            copies,
        })
    }

    pub fn read(&self, scan: &Scan) -> Result<BatchIter> {
        let Some(slot) = self.copies.iter().find(|slot| same(&slot.scan, scan)) else {
            return scan::scan(scan);
        };
        if let Some(batches) = slot.rows.get() {
            return Ok(Box::new(batches.clone().into_iter().map(Ok)));
        }
        let mut source = scan::scan(scan)?;
        let saved = slot.rows.clone();
        let mut pending = Some(Vec::new());
        let mut remaining = self.allowance;
        Ok(Box::new(std::iter::from_fn(move || {
            let next = source.next();
            match &next {
                Some(Ok(b)) if b.get_array_memory_size() <= remaining => {
                    if let Some(batches) = &mut pending {
                        remaining -= b.get_array_memory_size();
                        batches.push(b.clone());
                    }
                }
                Some(_) => pending = None,
                None => {
                    if let Some(batches) = pending.take() {
                        let _ = saved.set(batches);
                    }
                }
            }
            next
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use biggo_plan::{ColType, DataType, Field, Schema};
    use std::io::Write;

    #[test]
    fn replay_is_complete_and_query_local() -> Result<()> {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(file, "n\n42").unwrap();
        let schema = Arc::new(Schema::new(vec![Field::new(
            "n",
            ColType::required(DataType::Int),
        )]));
        let scan = Scan {
            format: Format::Csv,
            path: file.path().into(),
            display_path: "numbers.csv".into(),
            query: None,
            csv: Default::default(),
            read: Default::default(),
            declared: schema.clone(),
            schema,
            counted: false,
            filters: vec![],
            limit: None,
            notes: Default::default(),
        };
        let input = Arc::new(Plan::Scan(scan.clone()));
        let plan = Plan::Union {
            inputs: vec![input.clone(), input],
        };
        let cache = Cache::new(&plan);
        let partial = cache.read(&scan)?.next().unwrap()?;
        assert!(cache.copies[0].rows.get().is_none());
        let all = cache.read(&scan)?.collect::<Result<Vec<_>>>()?;
        assert_eq!(all, vec![partial]);
        assert!(cache.copies[0].rows.get().is_some());
        drop(file);
        assert_eq!(cache.read(&scan)?.collect::<Result<Vec<_>>>()?, all);
        assert!(Cache::new(&plan).read(&scan).is_err());
        Ok(())
    }
}
