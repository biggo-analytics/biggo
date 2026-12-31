# Written by .github/formula.py for each release.
class Biggo < Formula
  desc "Statically typed, pipeline-oriented language for data analysis"
  homepage "https://github.com/biggo-analytics/biggo"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/biggo-analytics/biggo/releases/download/v0.3.0/biggo-aarch64-apple-darwin.tar.gz"
      sha256 "06cc73501c85f971ecebc2036945bd508b8f51603bdd981bdcc735c95b82b487"
    end
    on_intel do
      url "https://github.com/biggo-analytics/biggo/releases/download/v0.3.0/biggo-x86_64-apple-darwin.tar.gz"
      sha256 "a4be5cf2b96d0d7c13dc22d179b3a7e9752d0a3c6d125d66870d65f56d487a6d"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/biggo-analytics/biggo/releases/download/v0.3.0/biggo-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "585cfaf80f705447384a17438c1924c992534496a61e6508e6493f0cc9d30b75"
    end
    on_intel do
      url "https://github.com/biggo-analytics/biggo/releases/download/v0.3.0/biggo-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "42400ab65a8e55a9ad7c46a2b9d65165fd583b4c0c297c37ce9d9c6720dbbae5"
    end
  end

  def install
    bin.install "biggo"
  end

  test do
    (testpath/"sales.csv").write "region,qty\nnorth,2\nnorth,3\n"
    (testpath/"total.bgo").write <<~BIGGO
      type Sale = { region: string, qty: int }
      read_csv<Sale>("sales.csv") |> group(region) |> agg(total = sum(qty)) |> print()
    BIGGO
    assert_match(/north +\| +5/, shell_output("#{bin}/biggo run total.bgo"))
    assert_match version.to_s, shell_output("#{bin}/biggo --version")
  end
end
