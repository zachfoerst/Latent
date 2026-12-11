# Decision 0006 — One edit store for Qt and the sync endpoint

**Adopted December 11, 2026.** Qt, the desktop CLI and the paired iPhone use the same `latent-edit/v1` document. The asset key is the catalog's existing `PhotoId`.

Use one local directory per library. The catalog file holds original references, metadata and preferences. Its sibling `sync/sync.sqlite` holds current edits, field versions, device operations, revision history and the desktop undo cursor. The endpoint serves the selected assets from this store. Desktop-only photos receive private rows on their first edit. Sharing one later keeps its parameters. Back up the catalog and sync state together with the applications closed, or use SQLite backup APIs.

The default Qt and daemon paths agree. For a custom library, give both processes the same `--catalog` and `--assets`. For an existing endpoint with a custom `--state DIR`, launch Qt with `LATENT_SYNC_STATE_DIR=DIR`. The CLI accepts the same environment variable. Independent libraries should have independent state directories.

Each process and render worker owns its SQLite connections. Both databases use WAL and busy timeouts. Catalog schema checks and migrations run under one writer lock. Edit writers acquire an immediate transaction. Desktop commits, undo/redo, phone operations and CLI edits use the same revision writer, which updates the parameters, field versions, change counter and append-only revision log together. A Qt gesture submits its base and changed state. Concurrent changes to other fields survive, and an overlapping change to the same field prompts a reload. The pull cursor and returned asset changes share a database snapshot.

The undo timeline is distinct from the sync revision log. Undo and redo publish the restored parameters as new revisions. A new edit after undo discards the redo branch. Qt polls the store counter every 750 ms, then reloads the selected asset if its revision changed. A held Before view or active slider drag defers that refresh. The Before view keeps the selected framing and neutralizes the tonal adjustments.

## Earlier catalogs

Catalog migration 3 maps saved phase-2 slider positions to v1 units. Exposure keeps its stops. Temperature, tint, contrast and saturation are multiplied by 100. Disabled crops become the full frame. The earlier WB and contrast calculations differed, so migrated images can look different at the same slider position.

On opening an old catalog, the library imports each photo's states and cursor into the edit store. It clears that photo's old rows after the store transaction succeeds. If the store already contains a history for the photo, its current state wins and the catalog retains the legacy documents for recovery. This also makes interruption between the two database commits safe.

## Rendering and temperature

Full-size detail and export apply the shared edit kernel to the original decode. The auto reference white is measured before cropping. Little CMS converts the resulting display-linear AP1 pixels to the monitor profile or embedded export sRGB. The smart preview carries its full-image reference white for the phone.

Qt estimates the as-shot correlated color temperature from LibRaw's camera WB gains and XYZ-to-camera matrix. The estimate only labels the control. Missing gains, unusable matrices or illuminants too far from the Planckian locus give a relative mired label. The iPhone also uses the relative parameter. Adding Kelvin metadata to smart previews is tracked in P3-6.
