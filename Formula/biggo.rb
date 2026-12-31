# Written by .github/formula.py for each release.
class Biggo < Formula
  desc "Statically typed, pipeline-oriented language for data analysis"
  homepage "https://github.com/biggo-analytics/biggo"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/biggo-analytics/biggo/releases/download/v0.4.0/biggo-aarch64-apple-darwin.tar.gz"
      sha256 "5a72bae687a103e2aaafcad8d41def86f24976c0035d14bd1420ecd39db615b2"
    end
    on_intel do
      url "https://github.com/biggo-analytics/biggo/releases/download/v0.4.0/biggo-x86_64-apple-darwin.tar.gz"
      sha256 "2a84548a8ad9fa2635c028fd79ad0a3d81d48823f9eb79ec2b9ae71f1cf3d2cd"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/biggo-analytics/biggo/releases/download/v0.4.0/biggo-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "4c13af0c326f07c47ac397d2bbea07d9892b17b59a51252db76a93b4f54862ad"
    end
    on_intel do
      url "https://github.com/biggo-analytics/biggo/releases/download/v0.4.0/biggo-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "809ff52921d70b4abdf76d89538a2bbff4ed39123e86842c292736c3b8131ca0"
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
