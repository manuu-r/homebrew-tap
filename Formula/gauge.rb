class Gauge < Formula
  desc "Monitor Codex, Claude and Cursor quotas in the macOS menu bar"
  homepage "https://github.com/manuu-r/homebrew-tap"
  url "https://github.com/manuu-r/homebrew-tap/archive/refs/tags/v0.2.0.tar.gz"
  sha256 "90e36ed50b724aa5d70ad88f32fa6f60c8f0b62546e59a716bf6770cc2fdec2f"
  license "MIT"
  head "https://github.com/manuu-r/homebrew-tap.git", branch: "main"

  bottle do
    root_url "https://github.com/manuu-r/homebrew-tap/releases/download/v0.2.0"
    rebuild 1
    sha256 cellar: :any_skip_relocation, arm64_sequoia: "b37db2029fa48708898787377f817ea9d1741bff61e7f238b876178bc1e7f82f"
  end

  depends_on "rust" => :build
  # Reads the macOS keychain via security(1) and drives the macOS menu bar.
  depends_on :macos

  def install
    system "cargo", "install", *std_cargo_args

    app = prefix/"Gauge.app"
    binary = bin/"gauge"
    (app/"Contents/MacOS").install binary
    (app/"Contents/Resources").install "packaging/Gauge.icns"
    (app/"Contents").install "packaging/Info.plist"
    system "plutil", "-replace", "CFBundleShortVersionString", "-string", version,
           app/"Contents/Info.plist"
    system "codesign", "--force", "--deep", "--sign", "-", app

    # Keep the existing command-line snapshot utility available. Opening the
    # app bundle with no arguments starts the menu-bar app instead.
    bin.install_symlink app/"Contents/MacOS/gauge"
  end

  def caveats
    <<~EOS
      Open the standalone menu-bar app:
        open "#{opt_prefix}/Gauge.app"

      To keep it running across logins:
        brew services start gauge
    EOS
  end

  service do
    run [opt_prefix/"Gauge.app/Contents/MacOS/gauge", "--tray"]
    # Restart on a crash, but respect Quit from the menu, which exits 0.
    keep_alive successful_exit: false
    log_path var/"log/gauge.log"
    error_log_path var/"log/gauge.log"
  end

  test do
    assert_match "gauge #{version}", shell_output("#{bin}/gauge --version")
    assert_match "--tray", shell_output("#{bin}/gauge --help")
    assert_path_exists prefix/"Gauge.app/Contents/Info.plist"
    assert_path_exists prefix/"Gauge.app/Contents/Resources/Gauge.icns"
  end
end
