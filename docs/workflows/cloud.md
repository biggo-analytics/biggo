# Cloud object transfers

Use `biggo cloud <source> <destination>` to stage one file before running a program or publish one result after it runs. Biggo starts [rclone](https://rclone.org/) on your PATH. Install rclone and use `rclone config` to set up the named remote for the storage provider you need. Configure its root at the service level so the first path component selects the bucket or container.

| Object reference | rclone remote name | rclone backend |
| --- | --- | --- |
| `s3://reports/in/sales.parquet` | `biggo-s3` | `s3` |
| `gs://reports/in/sales.parquet` | `biggo-gcs` | `google cloud storage` |
| `az://reports/out/sales.csv` | `biggo-azure` | `azureblob` |

Use your provider's identity mechanism or a protected rclone configuration. Encrypted configurations must be unlocked noninteractively. Keep credentials and signed links out of command lines. Biggo suppresses provider diagnostics because they can include credentials.

For example, in a folder with a program that reads `sales.parquet` and writes `totals.csv`, run

```sh
biggo cloud s3://reports/in/sales.parquet sales.parquet
biggo run report.bgo
biggo cloud totals.csv az://reports/out/totals-2026-01.csv
```

Exactly one argument must be a local file. Use literal object names. Paths with relative components, wildcard patterns, percent escapes or URL query strings are unsupported. Directories and prefixes cannot be transferred. The destination directory must already exist locally. A download needs space for the complete file. Biggo checks the object's size and uses a hard link in the destination filesystem to publish the finished file without replacing an existing one.

Uploads request rclone's immutable and ignore-existing modes. Choose a new key for each result. The existence check and provider write are separate operations, so concurrent writers must coordinate or use provider-side protection. No overwrite option is provided.

To check the integration with a local alias and no cloud credentials, run

```sh
cargo test --locked -p biggo-cli --bin biggo cloud:: -- --include-ignored
```
