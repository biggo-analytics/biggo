"""Prints the Homebrew formula of a release: where its archives are, and their checksums.

usage: python3 .github/formula.py 0.3.0 SHA256SUMS > Formula/biggo.rb

SHA256SUMS is the file of that name in the release. release.yml does this for each release."""

import sys

version, sums = sys.argv[1:]
with open(sums, encoding="utf-8") as file:
    digests = {name: digest for digest, name in (line.split() for line in file)}


def archive(target: str) -> str:
    name = f"biggo-{target}.tar.gz"
    releases = "https://github.com/biggo-analytics/biggo/releases"
    return f'''      url "{releases}/download/v{version}/{name}"
      sha256 "{digests[name]}"'''


print(f'''# Written by .github/formula.py for each release.
class Biggo < Formula
  desc "Statically typed, pipeline-oriented language for data analysis"
  homepage "https://github.com/biggo-analytics/biggo"
  license "MIT"

  on_macos do
    on_arm do
{archive("aarch64-apple-darwin")}
    end
    on_intel do
{archive("x86_64-apple-darwin")}
    end
  end

  on_linux do
    on_arm do
{archive("aarch64-unknown-linux-gnu")}
    end
    on_intel do
{archive("x86_64-unknown-linux-gnu")}
    end
  end

  def install
    bin.install "biggo"
  end

  test do
    (testpath/"sales.csv").write "region,qty\\nnorth,2\\nnorth,3\\n"
    (testpath/"total.bgo").write <<~BIGGO
      type Sale = {{ region: string, qty: int }}
      read_csv<Sale>("sales.csv") |> group(region) |> agg(total = sum(qty)) |> print()
    BIGGO
    assert_match(/north +\\| +5/, shell_output("#{{bin}}/biggo run total.bgo"))
    assert_match version.to_s, shell_output("#{{bin}}/biggo --version")
  end
end''')
