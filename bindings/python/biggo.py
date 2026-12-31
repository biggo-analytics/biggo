"""Run trusted Biggo programs from Python 3 using the local CLI."""

import csv
import io
import os
import subprocess


def run(source, *args, stdin="", executable=None):
    """Return stdout. CalledProcessError carries the exit status and stderr."""
    command = [executable or os.getenv("BIGGO_BIN", "biggo"), "run", "-e", source, *args]
    # Text mode rewrites CR and CRLF, including those inside quoted CSV cells.
    result = subprocess.run(command, input=stdin.encode("utf-8"), capture_output=True)
    if result.returncode:
        # Keep program text and arguments out of the default exception message.
        raise subprocess.CalledProcessError(
            result.returncode, command[:3], output=result.stdout.decode("utf-8", "replace"),
            stderr=result.stderr.decode("utf-8", "replace"))
    return result.stdout.decode("utf-8")


def transform(source, records, *, executable=None):
    """Pass consistently keyed dictionaries through a CSV-in, CSV-out program."""
    records = iter(records)
    first = next(records, None)
    if not first or any(not isinstance(key, str) or not key for key in first):
        raise ValueError("at least one record with named columns is required")
    data = io.StringIO(newline="")
    writer = csv.DictWriter(data, fieldnames=list(first))
    writer.writeheader()
    writer.writerow(first)
    for record in records:
        if record.keys() != first.keys():
            raise ValueError("all records must have the same keys")
        writer.writerow(record)
    result = run(source, stdin=data.getvalue(), executable=executable)
    reader = csv.DictReader(io.StringIO(result, newline=""), strict=True)
    if (not reader.fieldnames or not all(reader.fieldnames)
            or len(set(reader.fieldnames)) != len(reader.fieldnames)):
        raise ValueError("expected CSV output with unique column names")
    rows = list(reader)
    if any(None in row or None in row.values() for row in rows):
        raise ValueError("inconsistent output width")
    return rows
