# Homebrew formula template for dotCipher/homebrew-tap.
# Update the version and sha256 values from SHA256SUMS.txt on each GitHub Release.
class Hardpoint < Formula
  desc "Open device-card registry and local MCP safety gatekeeper for AI agents"
  homepage "https://dotcipher.github.io/hardpoint/"
  license "Apache-2.0"
  version "0.1.0"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/dotCipher/hardpoint/releases/download/v#{version}/hardpoint-aarch64-apple-darwin.tar.gz"
      # sha256 "<from SHA256SUMS.txt>"
    else
      url "https://github.com/dotCipher/hardpoint/releases/download/v#{version}/hardpoint-x86_64-apple-darwin.tar.gz"
      # sha256 "<from SHA256SUMS.txt>"
    end
  end

  on_linux do
    url "https://github.com/dotCipher/hardpoint/releases/download/v#{version}/hardpoint-x86_64-unknown-linux-gnu.tar.gz"
    # sha256 "<from SHA256SUMS.txt>"
  end

  def install
    bin.install "hardpoint"
    pkgshare.install "catalog", "packaging", "tools"
  end

  def caveats
    <<~EOS
      Run `hardpoint inventory` to see matched devices, `hardpoint service install`
      to start the background daemon, and `hardpoint ui --open` for the local Web HUD.
      On macOS, run `sh #{pkgshare}/tools/macos-sign-setup.sh` once if you want a
      local code-signing identity that preserves Input Monitoring across rebuilds.
    EOS
  end

  test do
    assert_match "hardpoint", shell_output("#{bin}/hardpoint --version")
  end
end
