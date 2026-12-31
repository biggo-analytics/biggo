# Profile a query

```sh
biggo profile --threads 4 docs/workflows/sales.bgo
```

This command **runs the program**, including its writes. The sales example only prints a table. Use `biggo explain` for a plan that skips writes. Use `biggo explain --timings` for lighter instrumentation that skips resource sampling.

Each table query reports rows and elapsed wall time for each step. On Linux, macOS and Windows, Biggo also samples the following process counters around step startup and each request for another batch.

- **CPU** is time spent across all threads. It can exceed elapsed time on a multicore machine.
- **RSS** is the highest sampled resident memory of the process in KiB, including samples from input steps. A brief peak between samples can be missed. Different steps may include the same memory, so adding these numbers would double-count it.
- **Read and write** report process I/O in bytes. The meaning depends on the operating system.

| Operating system | Memory sample | I/O counters |
| --- | --- | --- |
| Linux | Resident set in `/proc/self/status` | Storage bytes from `read_bytes` and `write_bytes` in `/proc/self/io` |
| macOS | Resident size from `proc_pid_rusage` | Disk bytes read and written from the same call |
| Windows | Current working set from `GetProcessMemoryInfo` | Transfer counts from `GetProcessIoCounters`, including file, network and device I/O |

Cached reads can show zero storage bytes. Buffered writes may be charged to a later step. Windows can count transfers served by the file cache. Compare I/O measurements on the same operating system.

Wall time, CPU and I/O counts exclude the work of immediate inputs. Output covers work outside the root step, such as formatting or writing results. All figures are estimates because sampling itself takes time and other threads may be active. Compare profiles under similar load and use a release build for speed comparisons.

An unavailable counter appears as `n/a`. On other operating systems, the command reports rows and elapsed time with a notice about unavailable process counters.

A final [GPU summary](compute.md) reports the process's completed compute
dispatches. An adapter being available does not imply that this query used it.
