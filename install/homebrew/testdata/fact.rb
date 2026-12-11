class Fact < Formula
  desc "Define your software factory as code"
  homepage "https://github.com/liatrio-labs/fact"
  version "1.2.3"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/liatrio-labs/fact/releases/download/v1.2.3/fact-cli-v1.2.3-aarch64-apple-darwin.tar.gz"
      sha256 "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    end
    on_intel do
      url "https://github.com/liatrio-labs/fact/releases/download/v1.2.3/fact-cli-v1.2.3-x86_64-apple-darwin.tar.gz"
      sha256 "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/liatrio-labs/fact/releases/download/v1.2.3/fact-cli-v1.2.3-aarch64-unknown-linux-musl.tar.gz"
      sha256 "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    end
    on_intel do
      url "https://github.com/liatrio-labs/fact/releases/download/v1.2.3/fact-cli-v1.2.3-x86_64-unknown-linux-musl.tar.gz"
      sha256 "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"
    end
  end

  def install
    # Homebrew enters a lone top-level directory of the archive; look in both places to be safe.
    bin.install Dir["{.,*}/fact"].first
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/fact --version")
  end
end
