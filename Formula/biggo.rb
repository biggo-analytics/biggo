# Written by .github/formula.py for each release.
class Biggo < Formula
  desc "Statically typed, pipeline-oriented language for data analysis"
  homepage "https://github.com/biggo-analytics/biggo"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/biggo-analytics/biggo/releases/download/v1.0.0/biggo-aarch64-apple-darwin.tar.gz"
      sha256 "df21cc34180d30c8b0928e7bfde1e6a8b2a87878f8eefe9649f9c3365bb3f03c"
    end
    on_intel do
      url "https://github.com/biggo-analytics/biggo/releases/download/v1.0.0/biggo-x86_64-apple-darwin.tar.gz"
      sha256 "3dcc0cc0e4794a32e610aa449cceb46fbd290e5487c99842de87b2c8c00a9359"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/biggo-analytics/biggo/releases/download/v1.0.0/biggo-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "0df0a7ca309517ca848ea5ff129deafcf54b7cdbb354609ebc1d46253ceec744"
    end
    on_intel do
      url "https://github.com/biggo-analytics/biggo/releases/download/v1.0.0/biggo-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "b4757968e3666120b28a11f06fe8ed08a48a9cc9dc2b0450e5d82df0c7cd4c1a"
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
