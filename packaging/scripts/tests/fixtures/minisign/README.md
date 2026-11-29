# Test fixtures: minisign signatures from the Tauri CLI

Made once with `tauri signer generate` and `tauri signer sign` (Tauri CLI 2.12.6), so the
tests check the release scripts against what the real tool writes:

| File | What it is |
|---|---|
| `pubkey.txt` | public key of a key pair generated for these tests (key id `8B273A9F0B1CFD51`) |
| `sample.bin` | the signed file |
| `sample.v1.2.3.sig` | its signature, made with `--app-version 1.2.3` |
| `sample.noversion.sig` | its signature without a version in the trusted comment |
| `sample.otherkey.sig` | its signature by a second, unrelated key |

Both private keys were deleted as soon as the signatures existed. Nothing here can sign
anything, and this key must never be used as the app's updater key
(`check_updater_config.py` refuses it).
