class PytestLanguageServer < Formula
  desc "Blazingly fast Language Server Protocol implementation for pytest"
  homepage "https://github.com/bellini666/pytest-language-server"
  version "0.26.2"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/bellini666/pytest-language-server/releases/download/v0.26.2/pytest-language-server-aarch64-apple-darwin"
      sha256 "6f481eea3f7109480bf20d6d5d3b5c505c1abf8abd3d27ba5ca5733cccae4fcb"
    else
      url "https://github.com/bellini666/pytest-language-server/releases/download/v0.26.2/pytest-language-server-x86_64-apple-darwin"
      sha256 "f69f3bd85e3bcbfb57839479dabcbd6f833a29789187efa0167d6523bf97db4e"
    end
  end

  on_linux do
    if Hardware::CPU.arm? && Hardware::CPU.is_64_bit?
      url "https://github.com/bellini666/pytest-language-server/releases/download/v0.26.2/pytest-language-server-aarch64-unknown-linux-gnu"
      sha256 "89fad4be2334e9383b6b2f5e427f2ad49b09068ca4e61a982bb2b609ece969e9"
    else
      url "https://github.com/bellini666/pytest-language-server/releases/download/v0.26.2/pytest-language-server-x86_64-unknown-linux-gnu"
      sha256 "71fd5ac831b54dceafc2165a8063b7c820060ba68bf146aa6414bc90e5cc6516"
    end
  end

  def install
    bin.install cached_download => "pytest-language-server"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/pytest-language-server --version")
  end
end
