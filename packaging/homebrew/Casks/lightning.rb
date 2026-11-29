cask "lightning" do
  arch arm: "aarch64"

  version "__VERSION__"
  sha256 "__SHA256__"

  url "https://github.com/xuwenbolan/Lightning/releases/download/v#{version}/Lightning_#{version}_#{arch}.dmg",
      verified: "github.com/xuwenbolan/Lightning/"
  name "Lightning"
  desc "Cross-ecosystem P2P & OpenList transfer and clipboard sync tool"
  homepage "https://github.com/xuwenbolan/Lightning"

  depends_on arch: :arm64
  depends_on macos: ">= :ventura"

  # Lightning manages in-app updates via Tauri Updater (Ed25519 verified + active transfer lock).
  # Declaring `auto_updates true` prevents Homebrew from fighting the in-app updater.
  auto_updates true

  app "Lightning.app"

  caveats <<~EOS
    If this release was signed with a self-signed certificate (not Apple Notarized),
    macOS Gatekeeper may quarantine the first launch. You can remove quarantine via:
      xattr -cr /Applications/Lightning.app
  EOS

  zap trash: [
    "~/Library/Application Support/dev.lightning.Lightning",
    "~/Library/Caches/dev.lightning.Lightning",
    "~/Library/Preferences/dev.lightning.desktop.plist",
  ]
end
