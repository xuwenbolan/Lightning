cask "lightning" do
  arch arm: "aarch64"

  version "__VERSION__"
  sha256 "__SHA256__"

  url "https://github.com/xuwenbolan/Lightning/releases/download/v#{version}/Lightning_#{version}_#{arch}.dmg"
  name "Lightning"
  desc "Cross-device file transfer and clipboard sync"
  homepage "https://github.com/xuwenbolan/Lightning"

  # Lightning installs its own updates (each one checked against a signing key built into the
  # app). Without this, `brew upgrade` and the in-app updater would overwrite each other.
  auto_updates true
  depends_on arch: :arm64
  # A bare release name is a minimum; the string form ">= :ventura" is deprecated in Homebrew.
  # Homebrew names releases only: the app needs 13.3 (Safari 16.4's WebKit), which macOS
  # itself enforces from the app's LSMinimumSystemVersion.
  depends_on macos: :ventura

  app "Lightning.app"

  # Lightning stays in the menu bar after its window is closed, so it has to be asked to quit
  # before its files go. Nothing else belongs here: this stanza also runs on upgrade and
  # reinstall (where `quit` is skipped), and removing the login item at that point would
  # silently switch "Launch at login" off. The login item is removed by `zap` instead.
  uninstall quit: "dev.lightning.desktop"

  # `dev.lightning.Lightning` is the core's data folder (settings, history, device key, blob
  # store, logs); `dev.lightning.desktop` is the app bundle id, under which macOS and WebKit
  # keep window state and web data. Lightning.plist is the "Launch at login" agent.
  zap trash: [
    "~/Library/Application Support/dev.lightning.desktop",
    "~/Library/Application Support/dev.lightning.Lightning",
    "~/Library/Caches/dev.lightning.desktop",
    "~/Library/Caches/dev.lightning.Lightning",
    "~/Library/HTTPStorages/dev.lightning.desktop",
    "~/Library/HTTPStorages/dev.lightning.desktop.binarycookies",
    "~/Library/LaunchAgents/Lightning.plist",
    "~/Library/Preferences/dev.lightning.desktop.plist",
    "~/Library/Saved Application State/dev.lightning.desktop.savedState",
    "~/Library/WebKit/dev.lightning.desktop",
  ]

  caveats <<~EOS
    # not-notarized:begin
    This build of Lightning is not notarized by Apple, so macOS refuses to open it the
    first time. Homebrew has already checked the download against the SHA-256 recorded
    for this release. To allow it, try to open Lightning once, then choose "Open Anyway"
    under System Settings > Privacy & Security. Or remove the quarantine mark from this
    one app:
      xattr -dr com.apple.quarantine /Applications/Lightning.app

    # not-notarized:end
    `brew uninstall lightning` keeps your settings, history and paired devices, and
    leaves the "Launch at login" entry in place if it was on. To remove those as well:
      brew uninstall --zap lightning
    Received files in ~/Downloads/Lightning are never removed.
  EOS
end
