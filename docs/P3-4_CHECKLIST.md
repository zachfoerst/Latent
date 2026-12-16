# P3-4 Acceptance walkthrough checklist (Spec §2)

Automate the Mac half with `scripts/p3-4-mac-half.sh <raw-or-folder>`. The rest needs a
signed physical iPhone on the same Wi-Fi as the 16 GB Mac (see `ios/README.md`).

| # | Spec step | How to run | Pass criteria |
|---|-----------|------------|---------------|
| 1 | Import RAW, no account | `scripts/p3-4-mac-half.sh …` or Qt import | Files appear in catalog; originals untouched |
| 2 | Edit + export JPEG/TIFF | Qt or `latent-cli export <id> -o out.jpg` | Export looks correct; original RAW byte-identical |
| 3 | Relaunch; edits persist | Quit/reopen desktop | Same params/revision |
| 4 | Pair + sync; phone → Mac | `latent-syncd serve` + iPhone Mac sheet + `approve` | Phone library fills; phone edit lands on Mac |
| 5 | Offline edit, kill/reopen | Airplane mode → edit → force-quit → reconnect | No duplicate ops; outbox drains once |
| 6 | Matched profile + full-res | Desktop export of synced params vs phone preview look | Same look (within lossy smart-preview limits); `render-full` / JPEG matches intent |
| 7 | Memory / latency | Activity Monitor + phone editor | Note RSS on 16 GB Mac; editor re-render ms from Instruments / console |

## Simulator recipe (not a substitute for hardware)

```sh
./ios/build-rust.sh && (cd ios && xcodegen generate)
# Build & install Debug to a booted simulator (see ios/README.md), then:
xcrun simctl launch booted app.latent.mobile \
  -LatentPairAddress 127.0.0.1:47811
# On the Mac: latent-syncd serve --port 47811  (and approve when prompted)
```

Bonjour, Local Network permission, Wi-Fi drop, and real-device GPU/memory are **not** covered
by the simulator.

## Metrics template (step 7)

| Metric | Value | Notes |
|--------|-------|-------|
| Mac RSS while idle with catalog open | | 16 GB machine |
| Mac RSS during `serve` + sync | | |
| Phone sync duration (push+pull+previews) | | |
| Phone editor re-render (ms) | | After slider move |
| Peak phone memory | | Xcode memory gauge |
