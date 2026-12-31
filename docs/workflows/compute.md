# Parallel execution on desktop systems

Biggo runs without a GPU. The default worker count follows the operating
system's available parallelism, which can be less than the number of logical
CPUs in a virtual machine or container. Set `RAYON_NUM_THREADS` or supply
`--threads N` before the program. An explicit count takes precedence.

```sh
biggo doctor
biggo run --threads 4 docs/workflows/sales-th.bgo
biggo stats --threads 4 docs/workflows/sales-th.csv จำนวน
biggo profile --threads 4 docs/workflows/sales.bgo
```

For a throughput comparison, build with `cargo build --release --locked -p biggo-cli`
and run the same workload several times on one thread and on the intended
worker count. Use an otherwise idle machine. The first call can include
driver initialization, pipeline compilation and cold file caches.
[Profiling](profile.md) runs all writes in the program.

## What uses multiple CPU cores

- The engine schedules batches on Rayon. Large inputs can overlap decoding
  with reading, split column conversion across workers and build eligible
  numeric join indexes in parallel.
- A grouped aggregate assigns its partial groups to merge workers. Wide
  aggregate lists can also run independent calls in parallel.
- Large windows can share work across functions and complete partitions.
  A partition's ordering and peer relationships stay intact. A single
  partition cannot always be split.
- `stats`, `resample`, `validate`, `evolve` and `text` accept `--threads`.
  A CSV reader resolves quoted lines and fields before dispatching chunks.
  Parallel conversions are consumed in order. Uniqueness checks, error
  reporting and floating-point updates preserve input order. Text sorting
  is stable and parallel. It needs the full dataset in memory.

For small files, few groups, skewed keys or a slow disk, fewer workers can
finish sooner. More threads can increase memory use. See the [memory budget](../12-workflows.md)
for operators that can spill.

## GPU selection

| System | Native compute backend |
| --- | --- |
| Linux | Vulkan |
| macOS | Metal |
| Windows | Direct3D 12 or Vulkan |

A compatible driver must expose a compute adapter. No SDK installation is
needed for a supported runtime. Use `biggo doctor` to check the device names
and backends available to this process. A VM or remote session may expose
only CPU rendering. Device detection does not measure speed.

| BIGGO_GPU | Behavior |
| --- | --- |
| `auto` (default) | Try hardware when an eligible batch meets the size and work thresholds. |
| `off` | Skip device probing and run on the CPU. |
| `on` | Try hardware on all eligible batches, including small ones. |
| `software` | Test the compute path with a software device such as Mesa Lavapipe. |

On Linux or macOS, compare two runs with

```sh
BIGGO_GPU=off biggo profile docs/workflows/sales.bgo
BIGGO_GPU=on biggo profile docs/workflows/sales.bgo
```

Or in PowerShell

```powershell
$env:BIGGO_GPU = 'on'
biggo profile docs/workflows/sales.bgo
Remove-Item Env:BIGGO_GPU
```

The last line of `profile` reports whether an adapter was used and the
number of completed compute dispatches and rows submitted. A row processed
by two kernels counts twice. CPU, I/O and RSS are host process counters.
These counters do not measure GPU utilization, VRAM or device time.

## Eligible computations

- Integer columns and integer literals can be compared with `==`, `!=`,
  `<`, `<=`, `>` and `>=`, combined by boolean operators, or tested for
  membership in a literal integer list. Biggo fuses the supported part
  into a compute shader and reuses compiled pipelines. A predicate can
  reference at most eight columns and contain at most 64 boolean nodes.
  The automatic path starts at 8,192 rows for a compound predicate with
  at least five comparisons or an `in` list of at least 256 values.
- The engine can reduce a nonempty integer column to a sum, mean, minimum
  or maximum for a single group. Workgroups of 128 rows compute partial
  results, then the host merges them with the same wide sums as the CPU
  path. Automatic selection requires 131,072 rows in one batch. Ordinary
  CSV batches are smaller, so use `on` when testing reductions there.
- Integer values travel as two 32-bit words, preserving their full range.
  Kernels handle up to 1,048,576 rows in one batch. Actual nulls in an
  input column, floating-point operations, decimal and string expressions,
  multiple groups and unsupported operations stay on the CPU.
- The scheduler tries discrete adapters first. Concurrent workers can
  use different adapters. When all are busy, a worker runs its batch on
  the CPU. A failed dispatch is retried on the CPU and that device is
  excluded for the remaining process lifetime.

Data transfer and shader compilation can dominate short queries. The
thresholds are heuristics. Check the result and wall time on the target
machine before choosing a mode for repeated workloads.

## Verification

The ordinary test compares CPU output with the default mode. To require
real shader dispatch during the test, set `BIGGO_TEST_GPU=software` with
a software Vulkan adapter installed or `BIGGO_TEST_GPU=on` on a supported
GPU, then run `cargo test --locked -p biggo-cli --test compute`. The test
compares exact output, signed 64-bit boundaries, partial workgroups and
overflow errors. Linux CI runs the software test.

To measure CPU scaling, run the following from the source checkout with
Python 3. The script generates data in a temporary folder, alternates
configurations, checks the answer every time and prints the median wall
time including process startup. The integer query additionally compares
CPU-only execution with the selected GPU mode. A forced mode requires
at least one dispatch. Software rendering is useful for checking results
but cannot predict hardware throughput.

```sh
python3 bench/parallel.py target/release/biggo --threads 4 --gpu auto
```
