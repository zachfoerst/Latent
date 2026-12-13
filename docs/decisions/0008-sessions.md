# Decision record 0008: Capture One–style Sessions

Status: **adopted.** Date: 2026-12-12. Code: `latent-app::sessions`, sync protocol v2
`sessions/v1`, desktop sidebar, iOS library hierarchy.

## What a Session is

A Session is a shoot-scoped library on disk, parallel to the free catalog
(`default.latent`):

```text
SessionName/
  Capture/ Selects/ Output/ Trash/
  session.latent
  session.previews/
  sync/
```

Folder membership is physical: moving Capture → Selects is a filesystem rename plus a
catalog path update (`relink_photo`). Photo IDs stay stable across moves.

## Why

Spec §7 asks for catalogs and eventually Capture One–style sessions. Sessions give a
clear per-shoot container that mobile can mirror as Session → folder → photos without
inventing a second organisational model.

## Sync

Protocol version **2** adds `session_id`, `session_name`, and `folder` on `AssetRecord`
(serde defaults keep v1 peers working). Sharing from an open Session fills those fields
from the catalog key, session directory name, and path-derived folder. The iPhone groups
the flat asset list into the same tree.

## Non-goals (this pass)

- Tethered capture into Capture/
- Moving photos between sessions
- Replacing catalog mode
