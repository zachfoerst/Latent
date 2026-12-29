//! `latent` — the headless driver for Latent.
//!
//! This binary exists for three reasons:
//!
//! 1. It makes the whole pipeline runnable and measurable without the GUI, so a render can
//!    be checked, timed and compared on its own.
//! 2. It is the tool that produces the performance numbers quoted in the README, rather
//!    than those numbers being estimates.
//! 3. It exercises the same `latent-app` API the Qt shell uses, so a bug in the shared
//!    application layer shows up here too.
//!
//! It is deliberately not a second implementation of anything: every command goes through
//! [`latent_app::Library`].

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use latent_app::{
    create_session, default_asset_dir, default_backup_dir, default_catalog_path,
    default_sessions_root, list_backups, list_sessions, restore_backup, sqlite_version,
    verify_backup, BackupTrigger, BatchRenameRequest, CollisionPolicy, FolderOrganization,
    ImportMode, ImportOptions, Library, PlannedImportAction, PlannedRenameAction, RenameContext,
    RenderRequest, SortOrder, ENGINE_VERSION,
};
use latent_color::{ExposureMode, RenderIntent};
use latent_core::image::ImageRgb8;
use latent_render::{DecodeOptions, Demosaic, HighlightMode, OutputSpace};

mod library;

const USAGE: &str = "\
latent — Latent headless driver (phase 1: Foundation)

USAGE
    latent <command> [options]

CATALOG COMMANDS
    import <dir>          Import a folder of RAW files (default: add in place; supports
                          copy, move with verified copy, and app-managed organisation)
    rename [id|file ...]  Batch-rename catalogued photos and sidecars using a template
                          (--template <tpl> [--all] [--dry-run])
      --allow-duplicates  Catalog identical files at distinct paths
    list                  List catalogued photos
    collections [list]    Show saved smart collections (JSON lines)
    collections create <name> [--filter JSON] [--sort ORDER]
    collections update <id> [--name NAME] [--filter JSON] [--sort ORDER]
    collections show <id> | collections delete <id>
    duplicates [--keep <id|path>]    Review groups or mark the preferred copy
    relink --missing      Refresh availability and list missing photos
    relink <id|old-path> <new-path>  Verify and reconnect a moved original
    info <file>           Print what the decoder reports about one file
    failures              Show recorded import failures
    integrity             Check the catalog database, edit store, and migration history
    backup <subcommand>   Manage consistent catalog + edit-store backups (disposable caches
                          excluded): create | list | verify <dir> | restore <dir> | auto | policy
    diagnostics           Print engine, decoder, colour-management and catalog details

IMAGE COMMANDS
    render <file> -o <out.png>   Decode and render through the real pipeline to PNG
    export <id|file> -o <out>    Full-resolution JPEG/TIFF export with embedded sRGB
                                 (--profile srgb|display-p3|adobe-rgb|prophoto;
                                  container: --tiff or --tiff-bits 8|16, else the output
                                 extension .tif/.tiff; --quality N sets JPEG quality;
                                 --metadata all|no-location|copyright-only|none,
                                 --strip-gps, --strip-metadata)

METADATA & XMP COMMANDS
    meta <id|file> show [--json] Print full EXIF, GPS, IPTC, copyright and XMP sidecar info
    meta <id|file> set ...       Update IPTC/copyright/location fields (--title --caption
                                 --headline --creator --creator-title --copyright
                                 --copyright-marked true|false|clear --copyright-url
                                 --usage-terms --credit --source --instructions --job-id
                                 --caption-writer --sublocation --city --state --country
                                 --country-code)
    meta <id|file> write-xmp     Write companion .xmp sidecar (preserves foreign XMP)
    meta <id|file> read-xmp      Read companion .xmp sidecar into the catalog
    meta <id|file> refresh       Re-read EXIF/GPS/IPTC/XMP from original + sidecar

EDIT COMMANDS
    edit <id|file> show          Print the stored edit state
    edit <id|file> set           Apply --look/--exposure/--temperature/--tint/--contrast/
                                 --highlights/--shadows/--whites/--blacks/--saturation/--crop
                                 and commit a new revision
    edit <id|file> reset         Commit the identity state
    edit <id|file> undo|redo     Walk the persisted edit history
    edit <id|file> history       List committed revisions

    render/edit accept the same adjustment flags; on `render` they override the stored
    state without writing it, on `edit set` they commit it.

SETTINGS COMMANDS
    prefs [show]                 Show or set preferences
                                 (--memory-budget MB --disk-cache-limit MB
                                  --background-concurrency N
                                  --thumb-edge PX --thumb-quality Q
                                  --no-thumbs-on-import --auto-xmp --no-auto-xmp)
    cache stats|clear            Report or empty the disposable preview cache

    thumb  <file> -o <out.jpg>   Extract the embedded camera preview (labelled as such)
    bench  <file>                Measure decode and render time and memory
    demosaic-bench <file>        Benchmark all 7 Bayer demosaic algorithms & highlight modes
    highlight-spike <file>...    Measure RAW-domain highlight reconstruction on real files
    camera-audit                 Audit LibRaw support for the 6 priority camera models
    lens-profiles [file]         List built-in lens profiles (or match EXIF of <file>)
    preset <subcommand>          Manage reusable presets: list | create | apply | export | import | delete
    lut inspect <file>           Validate & inspect a .cube (1D/3D) or .3dl LUT file
    recipe <subcommand>          Manage export recipes: list | show | export | import | delete
    batch-export <recipe> --dest <dir> [--all | <id|file> ...]
                                 Batch-export catalog photos using an export recipe
    compare <ref> <cand>         Compare two PNGs or RAW renders (SSIM, PSNR, ΔE76, diff/side-by-side PNG)
    baseline create|verify ...   Create or verify controlled reference-render baselines (.json)

SESSION COMMANDS
    session new <name>    Create a Capture One–style Session under the Sessions root
    session list          List Sessions under the Sessions root
    session import <dir>  Copy RAWs into the open Session's Capture/ (--session <path>)

UTILITY COMMANDS
    capabilities          Print the linked LibRaw version and camera table
    fixtures <dir>        Write synthetic DNG test files (Latent's own, no camera data)
                          --width/--height resize every fixture (for benchmarking)
    version               Print version information
    help                  Print this message

COMMON OPTIONS
    --catalog <path>      Catalog file            (default: ~/Library/Application Support/Latent/default.latent)
    --assets <dir>        Preview cache directory (default: <catalog dir>/default.previews)
    --session <path>      Open a Session directory instead of --catalog/--assets
    --sessions-root <dir> Sessions root           (default: …/Latent/Sessions)
    --icc <path>          ICC profile to render against; without it Latent uses its
                          built-in sRGB and says so in every report

RENDER OPTIONS
    -o, --out <path>      Output file (required by render and thumb)
    --gpu                 Run ACES on the GPU (requires a working adapter)
    --half                Half-resolution decode with the fast demosaic
    --demosaic <name>     fast | vng | ppg | ahd | dcb | dht | aahd | best (default: ahd)
    --exposure <stops>    Exposure offset in stops (default: 0)
    --ref-white <value>   Fixed reference white; omit to derive one from the image
    --intent <name>       relative | perceptual | absolute (default: relative)
    --highlight <mode>    clip | unclip | blend | reconstruct[:3..9] | raw (default: clip)
                          raw = experimental RAW-domain reconstruction
                          Also applies to export, batch-export, import thumbnails,
                          bench, compare, baseline and info --decode
    --soft-highlights     experimental: negative --highlights uses a soft roll-off (CPU)
    --camera-profile <p>  Calibrated camera profile (.json AP1 matrix or .icc/.icm input)
    --lut <path>          Apply a .cube (1D/3D) or .3dl LUT during render
    --lut-intensity <pct> LUT blend intensity 0..100 (default: 100)
    --lut-space <space>   srgb | ap1-display | ap1-scene (default: srgb)
    --preset <id|path>    Apply a preset non-destructively to render overrides
    --green-matching      Enable LibRaw green-channel equilibration
    --16bit               Write a 16-bit PNG instead of 8-bit
    --high-precision      Evaluate the display transform at 16-bit linear instead of the
                          default fast 8-bit encoded path (~17x slower per pixel)
    --quiet               Suppress the render report

IMPORT OPTIONS
    --mode <name>         add | copy | move | managed  (default: add)
    --dest <dir>          Destination root (required for copy/move; optional for managed)
    --org <layout>        flat | preserve | date-ymd | date-ym | project | date-project |
                          custom:<template>            (default: date-ymd for managed, flat otherwise)
    --rename <template>   Filename template using {orig}, {custom}, {date}, {date_iso},
                          {year}, {month}, {day}, {time}, {client}, {project}, {session},
                          {camera}, {model}, {make}, {seq}, {seq:N} (extensions preserved)
    --custom <text>       Custom text for {custom}
    --client <name>       Client name for {client}
    --project <name>      Project name for {project}
    --session <name>      Session name for {session}
    --seq-start <n>       First sequence number        (default: 1)
    --seq-pad <n>         Sequence zero-padding digits (default: 4)
    --on-collision <pol>  fail | auto-suffix           (default: fail; never overwrites)
    --confirm-delete-source  Required explicit consent for --mode move
    --dry-run             Preview destinations, duplicates and collisions without writing
    --no-recursive        Do not descend into subdirectories
    --hidden              Include dot-files
    --no-previews         Do not extract embedded previews
    --attempt-unknown     Attempt files whose extension is not a known RAW type
    --verify              Also decode every imported file at preview quality, so a file
                          that is truncated after its header is reported at import time
                          instead of on first render (slower: one decompression per file)

BENCH OPTIONS
    --iterations <n>      Repeat the decode this many times (default: 3)
";

/// Make `latent x | head` exit quietly instead of dying with a backtrace.
///
/// Rust's `println!` panics on any stdout write error, including EPIPE, by design. That is
/// correct for a program whose output must not be lost, and wrong for a CLI whose output is
/// routinely piped through `head` or `less`. The panic hook turns a broken pipe into a
/// clean exit 0 and leaves every other panic on the default path.
fn install_pipe_tolerant_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let msg = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_string()))
            .unwrap_or_default();
        if msg.contains("Broken pipe") {
            // Flush nothing: the reader is gone. Exit without unwinding so no further
            // output is attempted.
            std::process::exit(0);
        }
        default_hook(info);
    }));
}

fn main() {
    install_pipe_tolerant_panic_hook();
    let args = Args::parse();
    let command = args.positional.first().cloned().unwrap_or_else(|| "help".to_string());

    // A CLI must not panic at the user. Every failure becomes a message on stderr and a
    // non-zero exit code, which is also what makes the commands usable in scripts.
    let result = match command.as_str() {
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(())
        }
        "version" | "--version" => cmd_version(),
        "capabilities" => cmd_capabilities(&args),
        "diagnostics" => cmd_diagnostics(&args),
        "fixtures" => cmd_fixtures(&args),
        "import" => cmd_import(&args),
        "session" => cmd_session(&args),
        "rename" => cmd_rename(&args),
        "list" => cmd_list(&args),
        "collections" => library::collections(&args),
        "duplicates" => library::duplicates(&args),
        "relink" => library::relink(&args),
        "info" => cmd_info(&args),
        "failures" => cmd_failures(&args),
        "integrity" => cmd_integrity(&args),
        "backup" => cmd_backup(&args),
        "render" => cmd_render(&args),
        "thumb" => cmd_thumb(&args),
        "bench" => cmd_bench(&args),
        "demosaic-bench" => cmd_demosaic_bench(&args),
        "highlight-spike" => cmd_highlight_spike(&args),
        "camera-audit" => cmd_camera_audit(),
        "lens-profiles" => cmd_lens_profiles(&args),
        "preset" => cmd_preset(&args),
        "lut" => cmd_lut(&args),
        "recipe" => cmd_recipe(&args),
        "batch-export" => cmd_batch_export(&args),
        "compare" => cmd_compare(&args),
        "baseline" => cmd_baseline(&args),
        "edit" => cmd_edit(&args),
        "meta" => cmd_meta(&args),
        "export" => cmd_export(&args),
        "prefs" => cmd_prefs(&args),
        "cache" => cmd_cache(&args),
        other => Err(format!(
            "unknown command {other:?}\n\nrun `latent help` for the command list"
        )),
    };

    if let Err(msg) = result {
        eprintln!("latent: {msg}");
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------------------
// Argument handling
// ---------------------------------------------------------------------------

struct Args {
    positional: Vec<String>,
    flags: HashMap<String, String>,
    booleans: Vec<String>,
}

impl Args {
    fn parse() -> Self {
        let raw: Vec<String> = std::env::args().skip(1).collect();
        let mut positional = Vec::new();
        let mut flags = HashMap::new();
        let mut booleans = Vec::new();
        let mut i = 0;
        while i < raw.len() {
            let a = &raw[i];
            if let Some(name) = a.strip_prefix("--").or_else(|| a.strip_prefix('-')) {
                // `-o` and `--out` both take a value; bare `--flag` forms do not.
                // A negative number is a value (`--highlights -80`), not another flag.
                let is_value = |v: &str| !v.starts_with('-') || v.parse::<f32>().is_ok();
                if name != "allow-duplicates" && raw.get(i + 1).is_some_and(|v| is_value(v)) {
                    flags.insert(name.to_string(), raw[i + 1].clone());
                    i += 2;
                    continue;
                }
                booleans.push(name.to_string());
            } else {
                positional.push(a.clone());
            }
            i += 1;
        }
        Args {
            positional,
            flags,
            booleans,
        }
    }

    fn flag(&self, names: &[&str]) -> Option<&str> {
        for n in names {
            if let Some(v) = self.flags.get(*n) {
                return Some(v.as_str());
            }
        }
        None
    }

    fn boolean(&self, names: &[&str]) -> bool {
        names.iter().any(|n| self.booleans.iter().any(|b| b == n))
    }

    fn positional(&self, index: usize) -> Result<String, String> {
        self.positional
            .get(index)
            .cloned()
            .ok_or_else(|| format!("missing required argument #{index}\n\nrun `latent help`"))
    }

    fn catalog(&self) -> PathBuf {
        self.flag(&["catalog"])
            .map(PathBuf::from)
            .unwrap_or_else(default_catalog_path)
    }

    fn assets(&self) -> PathBuf {
        self.flag(&["assets"])
            .map(PathBuf::from)
            .unwrap_or_else(default_asset_dir)
    }

    fn display_icc(&self) -> Result<Option<Vec<u8>>, String> {
        match self.flag(&["icc"]) {
            Some(p) => {
                let bytes = fs::read(p)
                    .map_err(|e| format!("cannot read ICC profile {p}: {e}"))?;
                Ok(Some(bytes))
            }
            None => Ok(None),
        }
    }

    fn open_library(&self) -> Result<Library, String> {
        let highlight = self.highlight()?;
        let icc = self.display_icc()?;
        let mut library = match self.flag(&["session"]) {
            Some(session) => Library::open_session(Path::new(session), icc),
            None => Library::open(&self.catalog(), &self.assets(), icc),
        }
        .map_err(|e| e.to_string())?;
        library.set_highlight_mode(highlight);
        Ok(library)
    }

    /// `--highlight`, which means the same thing to every command that decodes a RAW file.
    fn highlight(&self) -> Result<HighlightMode, String> {
        const MODES: &str = "clip, unclip, blend, reconstruct, reconstruct:3..9, raw";
        if self.boolean(&["highlight"]) {
            return Err(format!("--highlight needs a mode ({MODES})"));
        }
        let Some(name) = self.flag(&["highlight"]) else {
            return Ok(HighlightMode::default());
        };
        HighlightMode::parse(name)
            .ok_or_else(|| format!("unknown highlight mode {name:?} (try {MODES})"))
    }

    fn sessions_root(&self) -> PathBuf {
        self.flag(&["sessions-root"])
            .map(PathBuf::from)
            .unwrap_or_else(default_sessions_root)
    }

    fn usize_flag(&self, names: &[&str], default: usize) -> Result<usize, String> {
        match self.flag(names) {
            Some(v) => v
                .parse::<usize>()
                .map_err(|_| format!("{} expects a whole number, got {v:?}", names[0])),
            None => Ok(default),
        }
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

fn cmd_version() -> Result<(), String> {
    let (major, minor) = latent_color::lcms_version();
    println!("latent {ENGINE_VERSION}");
    println!("decoder:          {}", latent_render::decoder_summary());
    println!("colour management: Little CMS {major}.{minor}");
    println!("working space:    {} ({})", latent_color::WORKING_SPACE_NAME, latent_color::WORKING_SPACE_VERSION);
    println!("display transform: {}", latent_color::DISPLAY_TRANSFORM_NAME);
    println!("sqlite:           {}", sqlite_version());
    Ok(())
}

fn cmd_capabilities(args: &Args) -> Result<(), String> {
    println!("LibRaw version: {}", latent_render::libraw_version());
    let cameras = latent_render::camera_list();
    println!("cameras in the decoder's table: {}", cameras.len());
    println!();
    println!(
        "Known RAW extensions Latent's file pickers offer (a hint only — import asks the \
         decoder, it does not guess from the extension):"
    );
    println!("  {}", latent_render::KNOWN_RAW_EXTENSIONS.join(" "));
    if args.boolean(&["cameras", "all", "v"]) {
        println!();
        println!("Full camera table:");
        for c in &cameras {
            println!("  {c}");
        }
    } else {
        println!();
        println!("Priority cameras from the spec, matched against this build's table:");
        for needle in ["Panasonic", "Canon PowerShot", "Olympus", "TG-7", "Ricoh GR", "S9", "S1R"] {
            let hits: Vec<&String> = cameras
                .iter()
                .filter(|c| c.to_lowercase().contains(&needle.to_lowercase()))
                .collect();
            if hits.is_empty() {
                println!("  {needle:<18} — no match (not proof of lack of support)");
            } else {
                let shown: Vec<&str> = hits.iter().take(4).map(|s| s.as_str()).collect();
                let more = if hits.len() > 4 {
                    format!(" (+{} more)", hits.len() - 4)
                } else {
                    String::new()
                };
                println!("  {needle:<18} — {}{more}", shown.join("; "));
            }
        }
        println!();
        println!("Pass --cameras for the full table.");
        println!();
        println!(
            "NOTE: a name in this table means LibRaw recognises the camera, not that a\n\
             particular file decodes correctly. The only real test is `latent info <file>`\n\
             and `latent render <file>` on the owner's own photographs."
        );
    }
    Ok(())
}

fn cmd_diagnostics(args: &Args) -> Result<(), String> {
    let library = args.open_library()?;
    print!("{}", library.diagnostics().map_err(|e| e.to_string())?);
    Ok(())
}

fn cmd_fixtures(args: &Args) -> Result<(), String> {
    let dir = PathBuf::from(args.positional(1)?);
    let count = args.usize_flag(&["count", "n"], 6)?;
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;

    let mut specs = fixture_specs(count);
    // Optional size override, used to generate a benchmark file at a realistic resolution
    // without committing a large binary to the repository. A 48 MP uncompressed DNG is
    // about 92 MB, so this is deliberately not a default.
    let override_w = args.usize_flag(&["width"], 0)?;
    let override_h = args.usize_flag(&["height"], 0)?;
    if override_w > 0 && override_h > 0 {
        for (name, spec) in specs.iter_mut() {
            spec.width = override_w;
            spec.height = override_h;
            *name = name.replace(".dng", &format!("-{override_w}x{override_h}.dng"));
        }
    }
    println!(
        "Writing {} synthetic DNG fixtures to {}",
        specs.len(),
        dir.display()
    );
    println!(
        "These are generated by latent-dng-fixture: uncompressed Bayer mosaics in a real\n\
         DNG 1.4 container, written by Latent, containing no camera or third-party data.\n\
         They exercise the real LibRaw decode path but cannot validate a real camera.\n"
    );
    for (name, spec) in &specs {
        let path = dir.join(name);
        let n = latent_dng_fixture::write_dng(&path, spec)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        println!(
            "  {name:<26} {n:>7} bytes  {}x{} {} white={} black={} {:?}",
            spec.width, spec.height, spec.cfa.label(), spec.white_level, spec.black_level,
            describe_pattern(&spec.pattern)
        );
    }
    Ok(())
}

fn describe_pattern(p: &latent_dng_fixture::Pattern) -> String {
    use latent_dng_fixture::Pattern;
    match p {
        Pattern::Flat(rgb) => format!("flat rgb {rgb:?}"),
        Pattern::NeutralRamp { bands, max } => format!("{bands}-band neutral ramp to {max}"),
        Pattern::PrimaryPatches { max } => format!("R/G/B patches at {max}"),
        Pattern::Checkerboard { period, on, off } => {
            format!("{period}px checkerboard {on}/{off}")
        }
        Pattern::HueSweep { max } => format!("hue sweep, peak {max}"),
    }
}

fn fixture_specs(count: usize) -> Vec<(String, latent_dng_fixture::FixtureSpec)> {
    use latent_dng_fixture::{Cfa, FixtureSpec, Pattern};
    let mut all = vec![
        (
            "fixture-neutral-ramp.dng".to_string(),
            FixtureSpec {
                width: 512,
                height: 384,
                pattern: Pattern::NeutralRamp { bands: 16, max: 16383 },
                ..Default::default()
            },
        ),
        (
            "fixture-colour-patches.dng".to_string(),
            FixtureSpec {
                width: 384,
                height: 256,
                pattern: Pattern::PrimaryPatches { max: 14000 },
                ..Default::default()
            },
        ),
        (
            "fixture-checkerboard.dng".to_string(),
            FixtureSpec {
                width: 320,
                height: 240,
                pattern: Pattern::Checkerboard {
                    period: 8,
                    on: 14000,
                    off: 700,
                },
                ..Default::default()
            },
        ),
        (
            "fixture-rggb-12bit.dng".to_string(),
            FixtureSpec {
                width: 256,
                height: 192,
                cfa: Cfa::Rggb,
                white_level: 4095,
                black_level: 128,
                raw_bits: 12,
                pattern: Pattern::NeutralRamp { bands: 8, max: 4095 },
                camera_model: "Latent Synthetic 12-bit RGGB".to_string(),
                ..Default::default()
            },
        ),
        (
            "fixture-gbrg.dng".to_string(),
            FixtureSpec {
                width: 256,
                height: 192,
                cfa: Cfa::Gbrg,
                pattern: Pattern::PrimaryPatches { max: 12000 },
                camera_model: "Latent Synthetic GBRG".to_string(),
                ..Default::default()
            },
        ),
        (
            "fixture-bggr.dng".to_string(),
            FixtureSpec {
                width: 256,
                height: 192,
                cfa: Cfa::Bggr,
                pattern: Pattern::Checkerboard {
                    period: 16,
                    on: 11000,
                    off: 400,
                },
                camera_model: "Latent Synthetic BGGR".to_string(),
                ..Default::default()
            },
        ),
        (
            "fixture-hue-sweep.dng".to_string(),
            FixtureSpec {
                width: 800,
                height: 532,
                pattern: Pattern::HueSweep { max: 15000 },
                white_level: 16383,
                black_level: 0,
                camera_model: "Latent Synthetic Hue Sweep".to_string(),
                ..Default::default()
            },
        ),
        (
            "fixture-hue-sweep-dark.dng".to_string(),
            FixtureSpec {
                width: 800,
                height: 532,
                pattern: Pattern::HueSweep { max: 6000 },
                white_level: 16383,
                black_level: 0,
                camera_model: "Latent Synthetic Hue Sweep (underexposed)".to_string(),
                ..Default::default()
            },
        ),
        (
            "fixture-mid-grey.dng".to_string(),
            FixtureSpec {
                width: 128,
                height: 96,
                // 18% of the 14-bit white level: the reference point a display transform
                // is judged against.
                pattern: Pattern::Flat([2949, 2949, 2949]),
                camera_model: "Latent Synthetic Mid Grey".to_string(),
                ..Default::default()
            },
        ),
    ];
    all.truncate(count.max(1));
    all
}

fn cmd_session(args: &Args) -> Result<(), String> {
    let sub = args.positional(1)?;
    match sub.as_str() {
        "new" => {
            let name = args.positional(2)?;
            let root = args.sessions_root();
            let paths = create_session(&root, &name).map_err(|e| e.to_string())?;
            // Open once so session.latent and sync.sqlite exist.
            let _ = Library::open_session(&paths.root, None).map_err(|e| e.to_string())?;
            println!("created session {}", paths.root.display());
            Ok(())
        }
        "list" => {
            let root = args.sessions_root();
            let listed = list_sessions(&root).map_err(|e| e.to_string())?;
            if listed.is_empty() {
                println!("(no sessions under {})", root.display());
            }
            for s in listed {
                println!("{}\t{}", s.name, s.path.display());
            }
            Ok(())
        }
        "import" => {
            let dir = PathBuf::from(args.positional(2)?);
            let mut library = args.open_library()?;
            if library.session().is_none() {
                return Err("session import requires --session <path>".into());
            }
            let options = ImportOptions {
                recursive: !args.boolean(&["no-recursive"]),
                include_hidden: args.boolean(&["hidden", "include-hidden"]),
                extract_previews: !args.boolean(&["no-previews"]),
                attempt_unknown_extensions: args.boolean(&["attempt-unknown"]),
                verify_decode: args.boolean(&["verify", "verify-decode"]),
                render_missing_thumbnails: !args.boolean(&["no-thumbs"]),
                ..ImportOptions::default()
            };
            let report = library
                .import_into_capture(&dir, &options)
                .map_err(|e| e.to_string())?;
            println!("{}", report.summary());
            Ok(())
        }
        other => Err(format!(
            "unknown session subcommand {other:?}; use new|list|import"
        )),
    }
}

fn parse_cli_import_mode(s: &str) -> Result<ImportMode, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "add" | "add-in-place" | "inplace" => Ok(ImportMode::AddInPlace),
        "copy" => Ok(ImportMode::Copy),
        "move" => Ok(ImportMode::Move),
        "managed" => Ok(ImportMode::Managed),
        other => Err(format!(
            "unknown import mode {other:?}; expected add, copy, move, or managed"
        )),
    }
}

fn parse_rename_context(args: &Args) -> Result<RenameContext, String> {
    let seq_start = args.usize_flag(&["seq-start"], 1)? as u32;
    let seq_pad = args.usize_flag(&["seq-pad"], 4)?;
    Ok(RenameContext {
        custom_text: args.flag(&["custom"]).unwrap_or("").to_string(),
        client: args.flag(&["client"]).unwrap_or("").to_string(),
        project: args.flag(&["project"]).unwrap_or("").to_string(),
        session: args.flag(&["session"]).unwrap_or("").to_string(),
        sequence_start: seq_start,
        sequence_padding: seq_pad,
    })
}

fn cmd_import(args: &Args) -> Result<(), String> {
    let dir = PathBuf::from(args.positional(1)?);
    let mut library = args.open_library()?;
    let mode = match args.flag(&["mode"]) {
        Some(m) => parse_cli_import_mode(m)?,
        None => ImportMode::AddInPlace,
    };
    let folder_organization = match args.flag(&["org", "organize"]) {
        Some(o) => FolderOrganization::parse(o).map_err(|e| e.to_string())?,
        None if mode == ImportMode::Managed => FolderOrganization::ByDateYmd,
        None => FolderOrganization::Flat,
    };
    let collision_policy = match args.flag(&["on-collision", "collision"]) {
        Some(p) => CollisionPolicy::parse(p).map_err(|e| e.to_string())?,
        None => CollisionPolicy::Fail,
    };
    let options = ImportOptions {
        allow_duplicates: args.boolean(&["allow-duplicates"]),
        recursive: !args.boolean(&["no-recursive"]),
        include_hidden: args.boolean(&["hidden", "include-hidden"]),
        extract_previews: !args.boolean(&["no-previews"]),
        attempt_unknown_extensions: args.boolean(&["attempt-unknown"]),
        verify_decode: args.boolean(&["verify", "verify-decode"]),
        render_missing_thumbnails: !args.boolean(&["no-thumbs"]),
        mode,
        destination: args.flag(&["dest", "destination"]).map(PathBuf::from),
        folder_organization,
        rename_template: args.flag(&["rename", "template"]).map(String::from),
        rename_context: parse_rename_context(args)?,
        collision_policy,
        allow_delete_source: args.boolean(&["confirm-delete-source"]),
    };

    let dry_run = args.boolean(&["dry-run", "preview"]);
    if dry_run {
        if library.session().is_some() {
            return Err(
                "dry-run is not supported with --session; use `latent session import`".into(),
            );
        }
        let plan = library
            .preview_import(&dir, &options)
            .map_err(|e| e.to_string())?;
        println!("Import preview for {} ({})", dir.display(), plan.mode.label());
        if let Some(ref dest) = plan.destination_root {
            println!("  destination:  {}", dest.display());
            println!("  organisation: {}", options.folder_organization.label());
        }
        if let Some(ref tpl) = options.rename_template {
            println!("  rename:       {tpl}");
        }
        println!();
        for item in &plan.items {
            match &item.action {
                PlannedImportAction::Import => {
                    let suffix_note = if item.auto_suffixed { " [auto-suffixed]" } else { "" };
                    let sc_note = if item.sidecars.is_empty() {
                        String::new()
                    } else {
                        format!(" (+{} sidecar(s))", item.sidecars.len())
                    };
                    if item.source_path == item.destination_path {
                        println!("  + {}{sc_note}", item.source_path.display());
                    } else {
                        println!(
                            "  + {} -> {}{suffix_note}{sc_note}",
                            item.source_path.display(),
                            item.destination_path.display()
                        );
                    }
                }
                PlannedImportAction::DuplicatePath { .. } => {
                    println!("  = {} (already catalogued)", item.source_path.display());
                }
                PlannedImportAction::DuplicateContent { existing_path, .. } => {
                    println!(
                        "  = {} (identical content at {})",
                        item.source_path.display(),
                        existing_path.display()
                    );
                }
                PlannedImportAction::Collision { reason } => {
                    println!("  ! {} (collision: {reason})", item.source_path.display());
                }
                PlannedImportAction::Failure { reason } => {
                    println!("  ! {} ({reason})", item.source_path.display());
                }
            }
        }
        println!();
        println!("{}", plan.summary());
        if plan.requires_move_consent {
            println!(
                "note: pass --confirm-delete-source to execute --mode move (deletes originals only \
                 after verified copy and catalog commit)."
            );
        }
        println!("Dry run complete. Nothing was written or modified.");
        return Ok(());
    }

    if library.session().is_some() {
        println!("Importing {} into Session Capture (copy)", dir.display());
        let report = library
            .import_into_capture(&dir, &options)
            .map_err(|e| e.to_string())?;
        println!("{}", report.summary());
        return Ok(());
    }

    println!("Importing {} ({})", dir.display(), mode.label());
    println!("  catalog:  {}", args.catalog().display());
    println!("  previews: {}", args.assets().display());
    if let Some(ref dest) = options.destination {
        println!("  dest:     {}", dest.display());
    } else if mode == ImportMode::Managed {
        println!("  dest:     {}", latent_app::default_managed_originals_dir().display());
    }
    if mode != ImportMode::AddInPlace {
        println!("  layout:   {}", options.folder_organization.label());
    }
    if let Some(ref tpl) = options.rename_template {
        println!("  rename:   {tpl}");
    }
    println!();

    let started = Instant::now();
    let report = library
        .import_folder(&dir, &options)
        .map_err(|e| e.to_string())?;

    for p in &report.imported {
        let sc_note = if p.sidecars.is_empty() {
            String::new()
        } else {
            format!(" (+{} sidecar(s))", p.sidecars.len())
        };
        println!(
            "  + {} | {} | {}x{} | {}{sc_note}",
            p.path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.path.display().to_string()),
            p.camera,
            p.dimensions.0,
            p.dimensions.1,
            p.photo_id
        );
    }
    for d in &report.duplicates {
        let kind = if d.same_content_different_path {
            "identical content already catalogued elsewhere"
        } else {
            "already catalogued"
        };
        println!("  = {} ({kind})", d.path.display());
    }
    for c in &report.collisions {
        println!("  ! {} (collision -> {})", c.source_path.display(), c.destination_path.display());
        println!("      {}", c.reason);
    }
    for f in &report.failures {
        println!("  ! {}", f.path.display());
        println!("      {}", f.reason);
    }
    for f in &report.decode_failures {
        println!("  ~ {} was catalogued but CANNOT BE DECODED", f.path.display());
        println!("      {}", f.reason);
    }
    for f in &report.preview_failures {
        println!("  ~ {} imported; its embedded preview is unusable", f.path.display());
        println!("      {}", f.reason);
    }
    if report.skipped_not_raw > 0 {
        println!(
            "  - {} file(s) skipped: extension is not a known RAW type \
             (pass --attempt-unknown to try them anyway)",
            report.skipped_not_raw
        );
    }
    println!();
    println!("{}", report.summary());
    if !options.verify_decode {
        println!(
            "note: import validated file headers only. A file truncated after its header \
             would be catalogued and fail on first render; re-run with --verify to check \
             pixel data too."
        );
    }
    println!("wall clock for the import command: {:?}", started.elapsed());
    println!("catalog now holds {} photo(s)", library.photo_count().map_err(|e| e.to_string())?);
    println!();
    match mode {
        ImportMode::AddInPlace => {
            println!("Originals were opened read-only. Nothing was moved, renamed or rewritten.");
        }
        ImportMode::Copy | ImportMode::Managed => {
            println!(
                "Copies were verified with BLAKE3 checksums. Source originals were left untouched."
            );
        }
        ImportMode::Move => {
            println!(
                "Moved {} verified original(s) after BLAKE3 checksum verification and catalog commit.",
                report.sources_deleted
            );
        }
    }
    Ok(())
}

fn cmd_rename(args: &Args) -> Result<(), String> {
    let template = args
        .flag(&["template", "rename"])
        .ok_or_else(|| "missing --template <pattern> (e.g. --template '{date}_{seq:4}')".to_string())?
        .to_string();
    let collision_policy = match args.flag(&["on-collision", "collision"]) {
        Some(p) => CollisionPolicy::parse(p).map_err(|e| e.to_string())?,
        None => CollisionPolicy::Fail,
    };
    let request = BatchRenameRequest {
        template,
        context: parse_rename_context(args)?,
        collision_policy,
    };

    let mut library = args.open_library()?;
    let ids: Vec<latent_core::PhotoId> = if args.boolean(&["all"]) {
        let sort = match args.flag(&["sort"]) {
            Some("date-desc") => SortOrder::CaptureDateDesc,
            Some("date-asc") => SortOrder::CaptureDateAsc,
            Some("import") => SortOrder::ImportOrderAsc,
            Some("camera") => SortOrder::CameraAsc,
            _ => SortOrder::FileNameAsc,
        };
        library
            .photos(sort)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|p| p.photo_id)
            .collect()
    } else {
        if args.positional.len() < 2 {
            return Err("specify one or more photo ids/paths, or pass --all".into());
        }
        let mut out = Vec::new();
        for arg in &args.positional[1..] {
            out.push(resolve_photo(&library, arg)?.photo_id);
        }
        out
    };

    if ids.is_empty() {
        println!("No photos matched.");
        return Ok(());
    }

    if args.boolean(&["dry-run", "preview"]) {
        let plan = library
            .preview_batch_rename(&ids, &request)
            .map_err(|e| e.to_string())?;
        for item in &plan.items {
            match &item.action {
                PlannedRenameAction::Rename => {
                    let sc = if item.sidecars.is_empty() {
                        String::new()
                    } else {
                        format!(" (+{} sidecar(s))", item.sidecars.len())
                    };
                    println!(
                        "  ~ {} -> {}{sc}",
                        item.old_path.display(),
                        item.new_path.display()
                    );
                }
                PlannedRenameAction::Unchanged => {
                    println!("  = {} (unchanged)", item.old_path.display());
                }
                PlannedRenameAction::Missing => {
                    println!("  ! {} (missing on disk)", item.old_path.display());
                }
                PlannedRenameAction::Collision { reason } => {
                    println!("  ! {} (collision: {reason})", item.old_path.display());
                }
            }
        }
        println!();
        println!("{}", plan.summary());
        println!("Dry run complete. Nothing was renamed.");
        return Ok(());
    }

    let report = library
        .batch_rename(&ids, &request)
        .map_err(|e| e.to_string())?;
    for r in &report.renamed {
        let sc = if r.sidecars_renamed == 0 {
            String::new()
        } else {
            format!(" (+{} sidecar(s))", r.sidecars_renamed)
        };
        println!(
            "  ~ {} -> {}{sc}",
            r.old_path.display(),
            r.new_path.display()
        );
    }
    for f in &report.failures {
        println!("  ! {} ({})", f.path.display(), f.reason);
    }
    println!();
    println!("{}", report.summary());
    Ok(())
}

/// Accept a 32-hex photo id or a file path, and resolve either to a catalogued photo.
fn resolve_photo(
    library: &latent_app::Library,
    arg: &str,
) -> Result<latent_app::PhotoSummary, String> {
    if let Some(id) = latent_core::PhotoId::parse(arg) {
        return library
            .photos(latent_app::SortOrder::ImportOrderAsc)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|p| p.photo_id == id)
            .ok_or_else(|| format!("no photo with id {arg} in this catalog"));
    }
    let raw = PathBuf::from(arg);
    let path = raw.canonicalize().or_else(|_| std::path::absolute(&raw)).map_err(|e| e.to_string())?;
    let record = library
        .catalog()
        .photo_by_path(&raw)
        .and_then(|found| if found.is_none() && raw != path { library.catalog().photo_by_path(&path) } else { Ok(found) })
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{arg} is neither a photo id nor a catalogued path"))?;
    Ok(latent_app::PhotoSummary {
        photo_id: record.photo_id,
        file_name: record.file_name,
        path: record.file_path,
        camera: record.metadata.camera(),
        captured_at_unix: record.metadata.timestamp_unix,
        dimensions: (record.metadata.width, record.metadata.height),
        megapixels: record.metadata.megapixels(),
        online: record.online,
        has_preview: false,
        raw_bits: record.metadata.raw_bits,
        rating: record.rating,
        color_label: record.color_label,
        pick_flag: record.pick_flag,
    })
}

fn print_edit_state(id: &str, state: &latent_app::EditParams) {
    println!("photo {id}: {}", state.to_json());
    println!(
        "  look {} | exposure {:+.3} stops | temperature {:+.3} | tint {:+.3}",
        state.look.name(), state.exposure, state.temperature, state.tint
    );
    println!(
        "  contrast {:+.3} | highlights {:+.3} | shadows {:+.3} | whites {:+.3} | blacks {:+.3} | saturation {:+.3}",
        state.contrast, state.highlights, state.shadows, state.whites, state.blacks, state.saturation
    );
    if !state.levels.is_identity()
        || !state.curves.is_identity()
        || !state.hsl.is_neutral()
        || state.clarity != 0.0
        || state.sharpen_amount > 0.0
        || state.luma_nr > 0.0
        || state.chroma_nr > 0.0
    {
        println!(
            "  clarity {:+.1} | sharpen {:.1} (r={:.2}, t={:.1}) | nr luma {:.1} chroma {:.1} | levels {:.2}/{:.2}/{:.2}",
            state.clarity, state.sharpen_amount, state.sharpen_radius, state.sharpen_threshold,
            state.luma_nr, state.chroma_nr, state.levels.black, state.levels.gamma, state.levels.white
        );
    }
    if !state.crop.is_full() {
        println!(
            "  crop x={:.4} y={:.4} w={:.4} h={:.4}",
            state.crop.x, state.crop.y, state.crop.w, state.crop.h
        );
    }
}

fn parse_curve_flag(spec: &str) -> Result<latent_app::CurveChannel, String> {
    let mut pts = Vec::new();
    for pair in spec.split(',') {
        let (xs, ys) = pair
            .split_once(':')
            .ok_or("curve expects x:y,x:y,... in 0..1 (e.g. 0:0,0.25:0.18,0.75:0.84,1:1)")?;
        let x: f32 = xs.trim().parse().map_err(|_| "curve x must be a number in 0..1")?;
        let y: f32 = ys.trim().parse().map_err(|_| "curve y must be a number in 0..1")?;
        pts.push([x, y]);
    }
    Ok(latent_app::CurveChannel::from_points(&pts))
}

fn apply_edit_flags(args: &Args, state: &mut latent_app::EditParams) -> Result<(), String> {
    if let Some(v) = args.flag(&["look"]) {
        state.look = latent_app::Look::parse(&v)
            .ok_or("--look expects neutral, standard, portrait, or vivid")?;
    }
    if let Some(v) = args.flag(&["exposure"]) {
        state.exposure = v.parse().map_err(|_| "--exposure expects a number")?;
    }
    if let Some(v) = args.flag(&["temperature"]) {
        state.temperature = v.parse().map_err(|_| "--temperature expects -100..100")?;
    }
    if let Some(v) = args.flag(&["tint"]) {
        state.tint = v.parse().map_err(|_| "--tint expects -100..100")?;
    }
    if let Some(v) = args.flag(&["contrast"]) {
        state.contrast = v.parse().map_err(|_| "--contrast expects -100..100")?;
    }
    if let Some(v) = args.flag(&["highlights"]) {
        state.highlights = v.parse().map_err(|_| "--highlights expects -100..100")?;
    }
    if let Some(v) = args.flag(&["shadows"]) {
        state.shadows = v.parse().map_err(|_| "--shadows expects -100..100")?;
    }
    if let Some(v) = args.flag(&["whites"]) {
        state.whites = v.parse().map_err(|_| "--whites expects -100..100")?;
    }
    if let Some(v) = args.flag(&["blacks"]) {
        state.blacks = v.parse().map_err(|_| "--blacks expects -100..100")?;
    }
    if let Some(v) = args.flag(&["saturation"]) {
        state.saturation = v.parse().map_err(|_| "--saturation expects -100..100")?;
    }
    if let Some(v) = args.flag(&["clarity"]) {
        state.clarity = v.parse().map_err(|_| "--clarity expects -100..100")?;
    }
    if let Some(v) = args.flag(&["sharpen"]) {
        state.sharpen_amount = v.parse().map_err(|_| "--sharpen expects 0..150")?;
    }
    if let Some(v) = args.flag(&["sharpen-radius"]) {
        state.sharpen_radius = v.parse().map_err(|_| "--sharpen-radius expects 0.5..3.0")?;
    }
    if let Some(v) = args.flag(&["sharpen-threshold"]) {
        state.sharpen_threshold = v.parse().map_err(|_| "--sharpen-threshold expects 0..50")?;
    }
    if let Some(v) = args.flag(&["luma-nr"]) {
        state.luma_nr = v.parse().map_err(|_| "--luma-nr expects 0..100")?;
    }
    if let Some(v) = args.flag(&["chroma-nr"]) {
        state.chroma_nr = v.parse().map_err(|_| "--chroma-nr expects 0..100")?;
    }
    if let Some(v) = args.flag(&["lens-profile"]) {
        let focal_mm: f32 = match args.flag(&["focal-mm"]) {
            Some(f) => f.parse().map_err(|_| "--focal-mm expects a focal length in mm")?,
            None => 0.0,
        };
        let p = Path::new(&v);
        let profile = if p.exists() && p.extension().and_then(|e| e.to_str()) == Some("json") {
            latent_render::load_lens_profile(p).map_err(|e| e.to_string())?
        } else {
            let reg = latent_app::LensProfileRegistry::with_builtins();
            reg.by_id(&v)
                .cloned()
                .ok_or_else(|| format!("unknown lens profile {v:?} (run `latent lens-profiles`)"))?
        };
        state.optics = profile.evaluate(focal_mm);
    }
    if let Some(v) = args.flag(&["distortion"]) {
        state.optics.distortion = v.parse().map_err(|_| "--distortion expects -100..100")?;
    }
    if let Some(v) = args.flag(&["distortion-k2"]) {
        state.optics.distortion_k2 = v.parse().map_err(|_| "--distortion-k2 expects -100..100")?;
    }
    if let Some(v) = args.flag(&["vignette"]) {
        state.optics.vignette = v.parse().map_err(|_| "--vignette expects -100..100")?;
    }
    if let Some(v) = args.flag(&["vignette-midpoint"]) {
        state.optics.vignette_midpoint = v.parse().map_err(|_| "--vignette-midpoint expects 0..100")?;
    }
    if let Some(v) = args.flag(&["ca-red"]) {
        state.optics.ca_red = v.parse().map_err(|_| "--ca-red expects -100..100")?;
    }
    if let Some(v) = args.flag(&["ca-blue"]) {
        state.optics.ca_blue = v.parse().map_err(|_| "--ca-blue expects -100..100")?;
    }
    if let Some(v) = args.flag(&["defringe-purple"]) {
        state.optics.defringe_purple = v.parse().map_err(|_| "--defringe-purple expects 0..100")?;
    }
    if let Some(v) = args.flag(&["defringe-green"]) {
        state.optics.defringe_green = v.parse().map_err(|_| "--defringe-green expects 0..100")?;
    }
    if args.boolean(&["no-auto-scale"]) {
        state.optics.auto_scale = false;
    }
    if let Some(v) = args.flag(&["levels"]) {
        let n: Vec<f32> = v
            .split(',')
            .map(|p| p.trim().parse::<f32>().map_err(|_| "--levels expects black,gamma,white"))
            .collect::<Result<_, _>>()?;
        if n.len() != 3 {
            return Err("--levels expects black,gamma,white (e.g. 0.04,1.15,0.96)".into());
        }
        state.levels = latent_app::Levels { black: n[0], gamma: n[1], white: n[2] };
    }
    if let Some(v) = args.flag(&["curve-luma"]) {
        state.curves.luma = parse_curve_flag(&v)?;
    }
    if let Some(v) = args.flag(&["curve-r"]) {
        state.curves.red = parse_curve_flag(&v)?;
    }
    if let Some(v) = args.flag(&["curve-g"]) {
        state.curves.green = parse_curve_flag(&v)?;
    }
    if let Some(v) = args.flag(&["curve-b"]) {
        state.curves.blue = parse_curve_flag(&v)?;
    }
    if let Some(v) = args.flag(&["hsl"]) {
        let (color_name, vals) = v
            .split_once(':')
            .ok_or("--hsl expects <color>:<h>,<s_val>,<l_val> (e.g. red:10,-20,5)")?;
        let color = latent_app::HslColor::parse(color_name)
            .ok_or("unknown HSL colour (use red, orange, yellow, green, aqua, blue, purple, magenta)")?;
        let n: Vec<f32> = vals
            .split(',')
            .map(|p| p.trim().parse::<f32>().map_err(|_| "--hsl expects h,s,l numbers in -100..100"))
            .collect::<Result<_, _>>()?;
        if n.len() != 3 {
            return Err("--hsl expects <color>:h,s,l".into());
        }
        *state.hsl.band_mut(color) = latent_app::HslBand { hue: n[0], saturation: n[1], luminance: n[2] };
    }
    if let Some(c) = args.flag(&["crop"]) {
        let n: Vec<f32> = c
            .split(',')
            .map(|p| p.parse::<f32>().map_err(|_| "--crop expects x,y,w,h"))
            .collect::<Result<_, _>>()?;
        if n.len() != 4 {
            return Err("--crop expects x,y,w,h".into());
        }
        state.crop = latent_app::Crop { x: n[0], y: n[1], w: n[2], h: n[3] };
    }
    if args.boolean(&["no-crop"]) {
        state.crop = latent_app::Crop::default();
    }
    Ok(())
}

fn cmd_edit(args: &Args) -> Result<(), String> {
    let mut library = args.open_library()?;
    let target = args.positional(1)?;
    let action = args.positional(2).unwrap_or_else(|_| "show".to_string());
    let photo = resolve_photo(&library, &target)?;
    let id = photo.photo_id;

    match action.as_str() {
        "show" => {
            let state = library.edit(&id).map_err(|e| e.to_string())?;
            print_edit_state(&id.to_hex(), &state);
            let pos = library.edit_position(&id).map_err(|e| e.to_string())?;
            println!(
                "  history: {} committed state(s), cursor at {} (undo {}, redo {})",
                pos.history_len,
                pos.cursor,
                if pos.can_undo() { "available" } else { "-" },
                if pos.can_redo() { "available" } else { "-" }
            );
        }
        "set" => {
            let base = library.edit(&id).map_err(|e| e.to_string())?;
            let mut state = base;
            apply_edit_flags(args, &mut state)?;
            let revision = library.set_edit_from(&id, Some(&base), &state).map_err(|e| e.to_string())?;
            println!("committed revision {revision}");
            print_edit_state(&id.to_hex(), &library.edit(&id).map_err(|e| e.to_string())?);
        }
        "reset" => {
            let revision = library.reset_edit(&id).map_err(|e| e.to_string())?;
            println!("reset to identity as revision {revision}");
        }
        "undo" => match library.undo(&id).map_err(|e| e.to_string())? {
            Some(state) => {
                println!("undone; now at:");
                print_edit_state(&id.to_hex(), &state);
            }
            None => println!("nothing to undo"),
        },
        "redo" => match library.redo(&id).map_err(|e| e.to_string())? {
            Some(state) => {
                println!("redone; now at:");
                print_edit_state(&id.to_hex(), &state);
            }
            None => println!("nothing to redo"),
        },
        "history" => {
            let history = library.edit_history(&id).map_err(|e| e.to_string())?;
            if history.is_empty() {
                println!("no committed edits");
            }
            for r in &history {
                println!(
                    "  revision {} from {}: {}",
                    r.revision,
                    r.origin,
                    r.params.to_json()
                );
            }
        }
        other => return Err(format!("unknown edit action {other:?} (show, set, reset, undo, redo, history)")),
    }
    Ok(())
}

fn cmd_export(args: &Args) -> Result<(), String> {
    let library = args.open_library()?;
    let target = args.positional(1)?;
    let out = PathBuf::from(args.flag(&["o", "out", "output"]).ok_or("export requires -o <file>")?);
    let photo = resolve_photo(&library, &target)?;
    // The container comes from the flags when given, otherwise from the output extension:
    // silently writing JPEG bytes into a path the user named .tif would be a trap.
    let tiff_bits = args.usize_flag(&["tiff-bits"], 0)?;
    if tiff_bits != 0 && tiff_bits != 8 && tiff_bits != 16 {
        return Err("--tiff-bits accepts 8 or 16".to_string());
    }
    let extension = out
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    let wants_tiff =
        args.boolean(&["tiff"]) || tiff_bits == 16 || matches!(extension.as_deref(), Some("tif") | Some("tiff"));
    let format = if wants_tiff {
        latent_app::ExportFormat::Tiff {
            bits: if tiff_bits == 16 {
                latent_app::TiffDepth::Sixteen
            } else {
                latent_app::TiffDepth::Eight
            },
        }
    } else {
        latent_app::ExportFormat::Jpeg {
            quality: args.usize_flag(&["quality"], 92)? as u8,
        }
    };
    let meta_opts = if args.boolean(&["strip-metadata"]) {
        latent_app::ExportMetadataOptions::strip_all()
    } else if args.boolean(&["strip-gps"]) {
        latent_app::ExportMetadataOptions::no_location()
    } else if let Some(preset) = args.flag(&["metadata"]) {
        latent_app::ExportMetadataOptions::from_preset(preset).ok_or_else(|| {
            format!(
                "unknown --metadata preset {preset:?} (try all, no-location, copyright-only, none)"
            )
        })?
    } else {
        latent_app::ExportMetadataOptions::all()
    };
    let profile = match args.flag(&["profile"]) {
        Some(token) => latent_app::ExportProfile::parse(&token).ok_or_else(|| {
            format!(
                "unknown --profile {token:?} (try srgb, display-p3, adobe-rgb, prophoto)"
            )
        })?,
        None => latent_app::ExportProfile::Srgb,
    };
    let report = library
        .export_photo_with_profile(&photo.photo_id, &out, format, profile, meta_opts)
        .map_err(|e| e.to_string())?;
    println!("{}", report.summary());
    println!("edits applied: {}", report.edits.to_json());
    Ok(())
}

fn cmd_meta(args: &Args) -> Result<(), String> {
    let mut library = args.open_library()?;
    let target = args.positional(1)?;
    let action = args.positional(2).unwrap_or_else(|_| "show".to_string());
    let photo = resolve_photo(&library, &target)?;
    let id = photo.photo_id;

    match action.as_str() {
        "show" => {
            let meta = library.metadata(&id).map_err(|e| e.to_string())?;
            if args.boolean(&["json"]) {
                let json = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
                println!("{json}");
                return Ok(());
            }
            println!("photo: {} ({})", photo.file_name, id);
            print_photo_metadata(&meta);
            if let Some((path, hash)) = library.sidecar_info(&id).map_err(|e| e.to_string())? {
                println!("  XMP sidecar:  {path} (blake3 {}…)", &hash[..hash.len().min(12)]);
            }
        }
        "set" => {
            let mut iptc = library.metadata(&id).map_err(|e| e.to_string())?.iptc;
            let mut changed = false;
            macro_rules! set_str {
                ($flag:expr, $field:ident) => {
                    if let Some(v) = args.flag(&[$flag]) {
                        iptc.$field = if v.is_empty() { None } else { Some(v.to_string()) };
                        changed = true;
                    }
                };
            }
            set_str!("title", title);
            set_str!("caption", caption);
            set_str!("headline", headline);
            set_str!("creator", creator);
            set_str!("creator-title", creator_title);
            set_str!("copyright", copyright);
            set_str!("copyright-url", copyright_url);
            set_str!("usage-terms", usage_terms);
            set_str!("credit", credit);
            set_str!("source", source);
            set_str!("instructions", instructions);
            set_str!("job-id", job_id);
            set_str!("caption-writer", caption_writer);
            set_str!("sublocation", sublocation);
            set_str!("city", city);
            set_str!("state", state);
            set_str!("country", country);
            set_str!("country-code", country_code);
            if let Some(v) = args.flag(&["copyright-marked"]) {
                iptc.copyright_marked = match v.to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" | "copyrighted" => Some(true),
                    "false" | "0" | "no" | "public-domain" => Some(false),
                    "clear" | "unknown" | "" => None,
                    other => {
                        return Err(format!(
                            "invalid --copyright-marked {other:?} (try true, false, clear)"
                        ));
                    }
                };
                changed = true;
            }
            if !changed {
                return Err("meta set requires at least one metadata flag (e.g. --copyright, --creator, --title, --city)".into());
            }
            library
                .set_descriptive_metadata(&id, &iptc)
                .map_err(|e| e.to_string())?;
            println!("updated metadata for {} ({})", photo.file_name, id);
        }
        "write-xmp" => {
            let path = library.write_xmp_sidecar(&id).map_err(|e| e.to_string())?;
            println!("wrote XMP sidecar: {}", path.display());
        }
        "read-xmp" => {
            if library.read_xmp_sidecar(&id).map_err(|e| e.to_string())? {
                println!("loaded XMP sidecar into catalog for {} ({})", photo.file_name, id);
            } else {
                println!("no XMP sidecar found next to {}", photo.path.display());
            }
        }
        "refresh" => {
            let meta = library
                .refresh_metadata_from_source(&id)
                .map_err(|e| e.to_string())?;
            println!("refreshed metadata from source for {} ({})", photo.file_name, id);
            print_photo_metadata(&meta);
        }
        other => {
            return Err(format!(
                "unknown meta action {other:?} (try show, set, write-xmp, read-xmp, refresh)"
            ));
        }
    }
    Ok(())
}

fn print_photo_metadata(meta: &latent_app::PhotoMetadata) {
    let e = &meta.exif;
    if let Some(ref make) = e.make {
        println!("  make:         {make}");
    }
    if let Some(ref model) = e.model {
        println!("  model:        {model}");
    }
    if let Some(ref lens) = e.lens_model {
        println!("  lens:         {lens}");
    }
    if let Some(ref serial) = e.body_serial {
        println!("  body serial:  {serial}");
    }
    if let Some(ref dt) = e.date_time_original {
        let off = e.offset_time_original.as_deref().unwrap_or("");
        println!("  captured:     {dt}{off}");
    }
    if e.iso.is_some() || e.exposure_time.is_some() || e.f_number.is_some() || e.focal_length.is_some() {
        let iso = e.iso.map(|v| format!("ISO {v}")).unwrap_or_else(|| "ISO —".into());
        let exp = e.exposure_time.map(|r| format!("{}s", r.exposure_text())).unwrap_or_else(|| "—".into());
        let ap = e.f_number.map(|v| format!("f/{v:.1}")).unwrap_or_else(|| "—".into());
        let fl = e.focal_length.map(|v| format!("{v:.0}mm")).unwrap_or_else(|| "—".into());
        let fl35 = e.focal_length_35mm.map(|v| format!(" ({v}mm eq)")).unwrap_or_default();
        let bias = e.exposure_bias.map(|v| format!(" | {v:+.2} EV")).unwrap_or_default();
        println!("  exposure:     {iso} | {exp} | {ap} | {fl}{fl35}{bias}");
    }
    if let Some(ref gps) = e.gps {
        if let Some(pos) = gps.position {
            let alt = pos.altitude_m.map(|a| format!(" (alt {a:.1}m)")).unwrap_or_default();
            println!("  GPS:          {}{alt}", pos.text());
        }
    }
    let i = &meta.iptc;
    macro_rules! show_opt {
        ($label:expr, $val:expr) => {
            if let Some(ref s) = $val {
                println!("  {:<13} {s}", $label);
            }
        };
    }
    show_opt!("title:", i.title);
    show_opt!("headline:", i.headline);
    show_opt!("caption:", i.caption);
    show_opt!("creator:", i.creator);
    show_opt!("creator title:", i.creator_title);
    show_opt!("copyright:", i.copyright);
    if let Some(marked) = i.copyright_marked {
        println!("  rights status: {}", if marked { "Copyrighted" } else { "Public Domain" });
    }
    show_opt!("rights URL:", i.copyright_url);
    show_opt!("usage terms:", i.usage_terms);
    show_opt!("credit:", i.credit);
    show_opt!("source:", i.source);
    show_opt!("instructions:", i.instructions);
    show_opt!("job ID:", i.job_id);
    show_opt!("caption writer:", i.caption_writer);
    show_opt!("sublocation:", i.sublocation);
    show_opt!("city:", i.city);
    show_opt!("state:", i.state);
    show_opt!("country:", i.country);
    show_opt!("country code:", i.country_code);
    let c = &meta.culling;
    if let Some(r) = c.rating {
        if r > 0 {
            println!("  rating:       {r}/5");
        }
    }
    if let Some(label) = c.color_label.and_then(latent_meta::color_label_to_xmp) {
        println!("  color label:  {label}");
    }
    if let Some(pick) = c.pick_flag {
        if pick != 0 {
            println!("  pick flag:    {}", if pick > 0 { "Pick" } else { "Reject" });
        }
    }
    if !c.keywords.is_empty() {
        println!("  keywords:     {}", c.keywords.join(", "));
    }
}

fn cmd_prefs(args: &Args) -> Result<(), String> {
    let mut library = args.open_library()?;
    let mut prefs = library.preferences().map_err(|e| e.to_string())?;
    let mut changed = false;
    if let Some(v) = args.flag(&["memory-budget"]) {
        prefs.memory_budget_mb = Some(v.parse().map_err(|_| "--memory-budget expects MB")?);
        changed = true;
    }
    if let Some(v) = args.flag(&["disk-cache-limit"]) {
        let mb: u32 = v.parse().map_err(|_| "--disk-cache-limit expects MB (0 = unlimited)")?;
        prefs.disk_cache_limit_mb = if mb == 0 { None } else { Some(mb) };
        changed = true;
    }
    if let Some(v) = args.flag(&["background-concurrency"]) {
        let n: u32 = v
            .parse()
            .map_err(|_| "--background-concurrency expects an integer")?;
        prefs.background_concurrency = latent_app::clamp_concurrency(n);
        changed = true;
    }
    if let Some(v) = args.flag(&["thumb-edge"]) {
        prefs.thumbnail_max_edge = v.parse().map_err(|_| "--thumb-edge expects pixels")?;
        changed = true;
    }
    if let Some(v) = args.flag(&["thumb-quality"]) {
        prefs.thumbnail_quality = v.parse().map_err(|_| "--thumb-quality expects 1-100")?;
        changed = true;
    }
    if args.boolean(&["no-thumbs-on-import"]) {
        prefs.render_thumbnails_on_import = false;
        changed = true;
    }
    if args.boolean(&["thumbs-on-import"]) {
        prefs.render_thumbnails_on_import = true;
        changed = true;
    }
    if args.boolean(&["auto-xmp"]) {
        library.set_auto_write_xmp_sidecars(true).map_err(|e| e.to_string())?;
        changed = true;
    }
    if args.boolean(&["no-auto-xmp"]) {
        library.set_auto_write_xmp_sidecars(false).map_err(|e| e.to_string())?;
        changed = true;
    }
    if changed {
        library.set_preferences(&prefs).map_err(|e| e.to_string())?;
        println!("stored.");
    }
    println!("{}", prefs.describe());
    println!(
        "auto-write XMP sidecars: {}",
        library.auto_write_xmp_sidecars().map_err(|e| e.to_string())?
    );
    Ok(())
}

fn cmd_cache(args: &Args) -> Result<(), String> {
    let mut library = args.open_library()?;
    match args.positional(1).unwrap_or_else(|_| "stats".to_string()).as_str() {
        "stats" => {
            let stats = library.cache_stats().map_err(|e| e.to_string())?;
            println!("{}", stats.summary());
        }
        "clear" => {
            let before = library.clear_cache().map_err(|e| e.to_string())?;
            println!("cleared: {}", before.summary());
            println!("remaining: {}", library.cache_stats().map_err(|e| e.to_string())?.summary());
        }
        other => return Err(format!("unknown cache action {other:?} (stats, clear)")),
    }
    Ok(())
}

fn cmd_list(args: &Args) -> Result<(), String> {
    let library = args.open_library()?;
    let sort = library::sort(args.flag(&["sort"]).unwrap_or("capture-desc"))?;
    let photos = library.photos(sort).map_err(|e| e.to_string())?;
    if photos.is_empty() {
        println!("The catalog is empty. Import a folder with `latent import <dir>`.");
        return Ok(());
    }
    println!("{:<32} {:<28} {:<10} {:<19} {}", "PHOTO ID", "FILE", "PIXELS", "CAPTURED", "PREVIEW");
    for p in &photos {
        let captured = match p.captured_at_unix {
            Some(t) => format_unix(t),
            None => "(no timestamp)".to_string(),
        };
        let preview = if p.has_preview {
            "embedded camera preview"
        } else {
            "none"
        };
        println!(
            "{:<32} {:<28} {:<10} {:<19} {}",
            p.photo_id,
            truncate(&p.file_name, 28),
            format!("{}x{}", p.dimensions.0, p.dimensions.1),
            captured,
            preview
        );
    }
    println!();
    println!("{} photo(s)", photos.len());
    Ok(())
}

fn cmd_info(args: &Args) -> Result<(), String> {
    let path = PathBuf::from(args.positional(1)?);
    let (metadata, info) = latent_render::identify(&path).map_err(|e| e.to_string())?;
    println!("file: {}", path.display());
    println!("  size on disk: {} bytes", fs::metadata(&path).map(|m| m.len()).unwrap_or(0));
    println!("  camera:       {}", metadata.camera());
    println!("  normalised:   {} / {}", metadata.normalized_make, metadata.normalized_model);
    println!("  software:     {}", if metadata.software.is_empty() { "(none)" } else { &metadata.software });
    println!("  decoder:      {}", metadata.decoder);
    println!("  visible:      {}x{} ({:.1} MP)", metadata.width, metadata.height, metadata.megapixels());
    println!("  sensor area:  {}x{}", metadata.raw_width, metadata.raw_height);
    println!("  raw bits:     {}", metadata.raw_bits);
    println!("  black level:  {}", metadata.black_level);
    println!("  white level:  {}", metadata.white_level);
    println!("  data maximum: {}", info.data_maximum);
    println!("  colour order: {} (LibRaw cdesc; filters = {:#x})", metadata.colour_order, metadata.filters);
    println!("  bayer mosaic: {}", info.is_bayer_mosaic());
    println!("  foveon:       {}", info.is_foveon);
    println!("  raw count:    {}", info.raw_count);
    println!("  orientation:  {}", metadata.flip);
    if metadata.dng_version != 0 {
        println!(
            "  DNG version:  {} (packed {:#010x})",
            latent_render::dng_version_text(metadata.dng_version),
            metadata.dng_version
        );
    }
    println!(
        "  EXIF:         ISO {} | {}s | f/{} | {}mm",
        metadata.iso_speed, metadata.shutter_seconds, metadata.aperture, metadata.focal_length_mm
    );
    println!(
        "  captured:     {}",
        metadata.timestamp_unix.map(format_unix).unwrap_or_else(|| "(none)".into())
    );
    println!("  lens:         {}", if metadata.lens.is_empty() { "(none)" } else { &metadata.lens });
    if let Ok(loaded) = latent_meta::read_photo_metadata(&path) {
        if !loaded.metadata.is_empty() {
            println!("  --- deep metadata (EXIF/GPS/IPTC/XMP) ---");
            print_photo_metadata(&loaded.metadata);
            if let Some(sc) = loaded.sidecar_path {
                println!("  XMP sidecar:  {}", sc.display());
            }
        }
    }
    println!(
        "  embedded preview: {}",
        match info.embedded_preview {
            Some((w, h)) => format!("{w}x{h}"),
            None => "none".to_string(),
        }
    );
    println!("  decoder cam_xyz (diagnostic only, not used by Latent's colour pipeline):");
    for row in &info.cam_xyz {
        println!(
            "    [{:>10.6} {:>10.6} {:>10.6}]",
            f64::from(row[0]),
            f64::from(row[1]),
            f64::from(row[2])
        );
    }

    if args.boolean(&["decode"]) {
        println!();
        println!("Decoding (this reads the whole file)...");
        let library = args.open_library()?;
        let rendered = library
            .render_path(&path, &RenderRequest::default().with_highlight(library.highlight_mode()))
            .map_err(|e| e.to_string())?;
        print!("{}", rendered.report.describe());
    }
    Ok(())
}

fn cmd_failures(args: &Args) -> Result<(), String> {
    let library = args.open_library()?;
    let limit = args.usize_flag(&["limit", "n"], 50)?;
    let entries = library.recent_imports(limit).map_err(|e| e.to_string())?;
    let failures: Vec<_> = entries.iter().filter(|e| e.outcome == "failed").collect();
    if failures.is_empty() {
        println!("No recorded import failures in the last {limit} attempts.");
        return Ok(());
    }
    println!("{} recorded failure(s) in the last {limit} import attempts:", failures.len());
    for e in failures {
        println!("  {} — {}", e.file_path.display(), e.reason);
    }
    Ok(())
}

fn cmd_integrity(args: &Args) -> Result<(), String> {
    let library = args.open_library()?;
    let health = library.check_health().map_err(|e| e.to_string())?;
    println!("{}", health.catalog.summary());
    println!("{}", health.edit_store.summary());
    println!();
    println!("Applied migrations:");
    for m in library.catalog().applied_migrations().map_err(|e| e.to_string())? {
        println!(
            "  v{} — {} (checksum {}, applied {})",
            m.version,
            m.description,
            &m.checksum[..12],
            format_unix(m.applied_at_unix)
        );
    }
    println!();
    if health.is_healthy() {
        println!("Catalog and edit store are healthy.");
        Ok(())
    } else {
        Err("integrity check reported problems; see above".to_string())
    }
}

fn cmd_backup(args: &Args) -> Result<(), String> {
    let sub = args
        .positional
        .get(1)
        .map(String::as_str)
        .unwrap_or("list");
    let custom_dest = args.flag(&["dest", "dir"]).map(PathBuf::from);

    match sub {
        "create" | "now" => {
            let library = args.open_library()?;
            let rec = library
                .create_backup(custom_dest.as_deref(), BackupTrigger::Manual)
                .map_err(|e| e.to_string())?;
            println!("Created verified backup: {}", rec.path.display());
            println!(
                "  id:        {} ({})",
                rec.manifest.backup_id, rec.manifest.trigger
            );
            println!(
                "  contents:  {} photo(s), {} edit revision(s) (schema v{})",
                rec.manifest.photo_count,
                rec.manifest.edit_revision_count,
                rec.manifest.schema_version
            );
            println!(
                "  size:      {} bytes (catalog {} B + edit store {} B; preview cache excluded)",
                rec.total_bytes(),
                rec.manifest.catalog_bytes,
                rec.manifest.edit_store_bytes
            );
            println!("  catalog:   blake3:{}", rec.manifest.catalog_blake3);
            println!("  edits:     blake3:{}", rec.manifest.edit_store_blake3);
            Ok(())
        }
        "list" | "ls" => {
            let root = match custom_dest {
                Some(p) => p,
                None => default_backup_dir(&args.catalog()),
            };
            let records = list_backups(&root).map_err(|e| e.to_string())?;
            println!("Backups in {}:", root.display());
            if records.is_empty() {
                println!("  (none)");
                return Ok(());
            }
            for r in &records {
                println!(
                    "  {:<28} {:<11} {:>5} photo(s)  {:>6} rev(s)  {:>8} KB  {}",
                    r.manifest.backup_id,
                    r.manifest.trigger,
                    r.manifest.photo_count,
                    r.manifest.edit_revision_count,
                    (r.total_bytes() + 1023) / 1024,
                    format_unix(r.manifest.created_at_unix),
                );
            }
            Ok(())
        }
        "verify" | "check" => {
            let target = PathBuf::from(args.positional(2)?);
            let ver = verify_backup(&target).map_err(|e| e.to_string())?;
            println!("{}", ver.summary());
            if let Some(ref cat) = ver.catalog_integrity {
                println!("  catalog:    {}", cat.summary());
            }
            if let Some(ref ed) = ver.edit_store_integrity {
                println!("  edit store: {}", ed.summary());
            }
            if ver.is_healthy() {
                Ok(())
            } else {
                for issue in &ver.issues {
                    println!("  ! {issue}");
                }
                Err("backup verification failed".into())
            }
        }
        "restore" => {
            let target = PathBuf::from(args.positional(2)?);
            if !args.boolean(&["confirm-restore", "yes"]) {
                let ver = verify_backup(&target).map_err(|e| e.to_string())?;
                println!("{}", ver.summary());
                if !ver.is_healthy() {
                    return Err("cannot restore an unhealthy backup".into());
                }
                return Err(
                    "restore replaces the live catalog and edit store (after saving a pre-restore \
                     safety copy); re-run with --confirm-restore to execute"
                        .into(),
                );
            }
            let catalog_path = args.catalog();
            let asset_dir = args.assets();
            let edit_store_path = latent_app::editing::default_edit_store_path(&catalog_path);
            let report = restore_backup(&target, &catalog_path, &edit_store_path, &asset_dir)
                .map_err(|e| e.to_string())?;
            println!("{}", report.summary());
            println!("  catalog:    {}", report.restored_health.catalog.summary());
            println!("  edit store: {}", report.restored_health.edit_store.summary());
            if report.cleared_wal_files > 0 {
                println!("  cleared {} stale WAL/SHM sidecar file(s)", report.cleared_wal_files);
            }
            Ok(())
        }
        "auto" => {
            let mut library = args.open_library()?;
            match library.maybe_run_auto_backup().map_err(|e| e.to_string())? {
                Some(rec) => {
                    println!("Automatic backup created: {}", rec.path.display());
                    println!(
                        "  {} photo(s), {} edit revision(s), {} bytes",
                        rec.manifest.photo_count,
                        rec.manifest.edit_revision_count,
                        rec.total_bytes()
                    );
                }
                None => {
                    println!("No automatic backup needed (disabled, empty catalog, or recent backup exists).");
                }
            }
            Ok(())
        }
        "policy" => {
            let mut library = args.open_library()?;
            let mut policy = library.backup_policy().map_err(|e| e.to_string())?;
            let mut changed = false;
            if let Some(en) = args.flag(&["enabled", "auto"]) {
                policy.auto_backup_enabled = matches!(en, "true" | "1" | "on" | "yes");
                changed = true;
            }
            if let Some(h) = args.flag(&["interval-hours", "interval"]) {
                policy.interval_hours = h
                    .parse::<u32>()
                    .map_err(|_| format!("interval-hours must be a positive integer, got {h:?}"))?
                    .clamp(1, 8760);
                changed = true;
            }
            if let Some(r) = args.flag(&["retention", "keep"]) {
                policy.retention_count = r
                    .parse::<u32>()
                    .map_err(|_| format!("retention must be a positive integer, got {r:?}"))?
                    .clamp(1, 500);
                changed = true;
            }
            if changed {
                library
                    .set_backup_policy(&policy)
                    .map_err(|e| e.to_string())?;
                println!("Backup policy saved.");
            }
            println!(
                "auto_backup_enabled: {}\ninterval_hours:      {}\nretention_count:     {}\nbackup_dir:          {}",
                policy.auto_backup_enabled,
                policy.interval_hours,
                policy.retention_count,
                library
                    .backup_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| "(none)".into())
            );
            Ok(())
        }
        other => Err(format!(
            "unknown backup subcommand {other:?}; expected create, list, verify, restore, auto, or policy"
        )),
    }
}

fn cmd_render(args: &Args) -> Result<(), String> {
    let path = PathBuf::from(args.positional(1)?);
    let out = PathBuf::from(
        args.flag(&["o", "out", "output"])
            .ok_or("render requires -o <output.png>")?,
    );
    let mut request = render_request(args)?;
    if let Some(preset_ref) = args.flag(&["preset"]) {
        let lib = preset_library(args);
        let preset = lib.resolve(&preset_ref).map_err(|e| e.to_string())?;
        let base = request.edits_override.unwrap_or_default();
        request.edits_override = Some(preset.apply_to(&base));
    }
    let camera_profile = match args.flag(&["camera-profile"]) {
        Some(p) => Some(
            latent_render::load_camera_profile(Path::new(p)).map_err(|e| e.to_string())?,
        ),
        None => None,
    };
    let lut_spec: Option<(latent_app::Lut, f32)> = match args.flag(&["lut"]) {
        Some(p) => {
            let space_str = args.flag(&["lut-space"]).unwrap_or("srgb");
            let space = latent_app::LutColorSpace::parse(space_str).ok_or_else(|| {
                format!("unknown --lut-space {space_str:?} (try srgb, ap1-display, ap1-scene)")
            })?;
            let pct: f32 = match args.flag(&["lut-intensity"]) {
                Some(v) => v
                    .parse::<f32>()
                    .map_err(|_| "--lut-intensity expects a number in 0..100")?,
                None => 100.0,
            };
            if !pct.is_finite() || !(0.0..=100.0).contains(&pct) {
                return Err("--lut-intensity must be between 0 and 100".into());
            }
            let lut = latent_render::load_lut_file(Path::new(p), space)
                .map_err(|e| e.to_string())?;
            Some((lut, pct / 100.0))
        }
        None => None,
    };

    let started = Instant::now();
    let (image, report, provenance) = if camera_profile.is_some() || lut_spec.is_some() {
        let display = match args.display_icc()? {
            Some(bytes) => latent_color::DisplayProfile::from_display_icc(bytes)
                .map_err(|e| e.to_string())?,
            None => latent_color::DisplayProfile::srgb_fallback(),
        };
        let opts = latent_render::RenderOptions {
            decode: request.decode,
            exposure_mode: request.exposure_mode,
            exposure_stops: request.exposure_stops,
            intent: request.intent,
            precision: request.precision,
            edits: request.edits_override.unwrap_or_default(),
            mode: request.mode,
            soft_highlights: request.soft_highlights,
        };
        let lut_ref = lut_spec.as_ref().map(|(l, k)| (l, *k));
        let res = latent_render::render_with_camera_profile_and_lut(
            &path,
            &display,
            &opts,
            camera_profile.as_ref(),
            lut_ref,
        )
        .map_err(|e| e.to_string())?;
        (res.image, res.report, latent_core::meta::PreviewKind::LatentRender)
    } else {
        let library = args.open_library()?;
        let rendered = library
            .render_path(&path, &request)
            .map_err(|e| e.to_string())?;
        (rendered.image, rendered.report, rendered.provenance)
    };
    let wall = started.elapsed();

    let sixteen = args.boolean(&["16bit", "16"]);
    write_png(&out, &image, sixteen)?;

    if !args.boolean(&["quiet", "q"]) {
        if let Some(ref cam_prof) = camera_profile {
            println!("camera profile: {}", cam_prof.label());
        }
        if let Some((ref lut, intensity)) = lut_spec {
            println!(
                "LUT applied: {} (size {}, space {}, intensity {:.0}%)",
                lut.format.label(),
                lut.size(),
                lut.color_space.name(),
                intensity * 100.0,
            );
        }
        print!("{}", report.describe());
        println!("wrote {} ({}x{}, {}) in {:?}",
            out.display(),
            image.width(),
            image.height(),
            if sixteen { "16-bit PNG" } else { "8-bit PNG" },
            wall,
        );
        println!("resident set after render: {}", sample_rss());
        println!();
        println!("Provenance: {}", provenance.label());
    }
    Ok(())
}

fn cmd_thumb(args: &Args) -> Result<(), String> {
    let path = PathBuf::from(args.positional(1)?);
    let out = PathBuf::from(
        args.flag(&["o", "out", "output"])
            .ok_or("thumb requires -o <output.jpg>")?,
    );
    let Some(preview) = latent_render::embedded_preview(&path).map_err(|e| e.to_string())? else {
        return Err(format!(
            "{} has no usable embedded preview; nothing was written",
            path.display()
        ));
    };
    fs::write(&out, &preview.bytes).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    println!("wrote {} ({} bytes, {}x{}, {} payload) in {:?}",
        out.display(),
        preview.bytes.len(),
        preview.width,
        preview.height,
        preview.format,
        preview.elapsed,
    );
    println!();
    println!("PROVENANCE: {}", preview.provenance.label());
    println!(
        "This is the camera's own preview. It carries the camera's white balance, tone\n\
         curve and colour look, and is NOT a Latent render. Use `latent render` for that."
    );
    Ok(())
}

fn cmd_bench(args: &Args) -> Result<(), String> {
    let path = PathBuf::from(args.positional(1)?);
    let iterations = args.usize_flag(&["iterations", "n"], 3)?;
    let library = args.open_library()?;
    let request = render_request(args)?;

    println!("Benchmarking {}", path.display());
    println!("  engine:         {ENGINE_VERSION}");
    println!("  decoder:        {}", latent_render::decoder_summary());
    println!("  display target: {}", library.display_profile_label());
    println!(
        "  decode:         half_size={} demosaic={:?} highlight={:?}",
        request.decode.half_size, request.decode.demosaic, request.decode.highlight
    );
    println!("  iterations:     {iterations}");
    println!();

    let mut totals = Vec::new();
    for i in 0..iterations {
        // Each run measures the whole pipeline, not a hit in the in-memory cache.
        library.clear_render_cache();
        let rss_before = sample_rss();
        let started = Instant::now();
        let rendered = library
            .render_path(&path, &request)
            .map_err(|e| e.to_string())?;
        let wall = started.elapsed();
        let rss_after = sample_rss();
        totals.push(wall);
        println!("run {}: wall {:>10.3?} | {}", i + 1, wall, rendered.report.timings.summary());
        println!(
            "         scene-linear range [{:.4}, {:.4}] | clipped {} high / {} low | RSS {} -> {}",
            rendered.report.scene_linear_range.0,
            rendered.report.scene_linear_range.1,
            rendered.report.tone_stats.clipped_high,
            rendered.report.tone_stats.clipped_low,
            rss_before,
            rss_after,
        );
        if i == 0 {
            println!();
            println!("--- first-run report ---");
            print!("{}", rendered.report.describe());
            println!("------------------------");
            println!();
        }
    }

    let mean = totals.iter().sum::<std::time::Duration>() / totals.len() as u32;
    let best = totals.iter().min().copied().unwrap_or_default();
    let worst = totals.iter().max().copied().unwrap_or_default();
    println!("mean {mean:.3?} | best {best:.3?} | worst {worst:.3?} over {iterations} run(s)");
    println!("resident set now: {}", sample_rss());
    println!();
    println!(
        "Note: `resident set` is sampled with `ps`, so it is a snapshot, not a peak. For a\n\
        true peak run: /usr/bin/time -l latent bench <file>"
    );
    Ok(())
}

fn cmd_demosaic_bench(args: &Args) -> Result<(), String> {
    let path = PathBuf::from(args.positional(1)?);
    let mut base = DecodeOptions::full_quality();
    if args.boolean(&["green-matching"]) {
        base.green_matching = true;
    }
    let report = latent_render::benchmark_demosaic_and_highlights(&path, &base)
        .map_err(|e| e.to_string())?;
    print!("{}", report.format_table());
    Ok(())
}

fn cmd_highlight_spike(args: &Args) -> Result<(), String> {
    for file in &args.positional[1..] {
        let report = latent_render::highlight_spike::measure(Path::new(file))
            .map_err(|e| e.to_string())?;
        println!("{report}");
    }
    Ok(())
}

fn cmd_camera_audit() -> Result<(), String> {
    println!("Priority Camera Support Audit");
    println!("decoder: {}", latent_render::decoder_summary());
    println!();
    println!(
        "{:<26}  {:<6}  {:<14}  {}",
        "Camera", "Format", "Status", "LibRaw Table Match / Notes"
    );
    println!("{}", "-".repeat(86));
    for status in latent_render::audit_priority_cameras() {
        let state = if !status.matched_entries.is_empty() {
            "SUPPORTED"
        } else if status.is_native_dng {
            "NATIVE DNG"
        } else {
            "NOT LISTED"
        };
        let detail = if !status.matched_entries.is_empty() {
            status.matched_entries.join(", ")
        } else if status.is_native_dng {
            "Decodes via standard DNG tags (ColorMatrix1/2, AsShotNeutral)".to_string()
        } else {
            "Not in linked LibRaw table; verify with a real RAW or DNG-converted sample".to_string()
        };
        println!(
            "{:<26}  {:<6}  {:<14}  {}",
            status.name, status.format, state, detail
        );
    }
    Ok(())
}

fn cmd_lens_profiles(args: &Args) -> Result<(), String> {
    let reg = latent_app::LensProfileRegistry::with_builtins();
    if let Some(file) = args.positional.get(1) {
        let (meta, _) = latent_render::identify(Path::new(file)).map_err(|e| e.to_string())?;
        println!(
            "File: {} | camera: {} | focal: {:.1}mm",
            file,
            meta.camera(),
            meta.focal_length_mm
        );
        match reg.match_exif(&meta.make, &meta.model, meta.focal_length_mm) {
            Some((prof, optics)) => {
                println!("Matched profile: {} ({})", prof.id, prof.name);
                println!(
                    "  distortion={:+.1} k2={:+.1} vignette={:+.1} (mid {:.0}) ca_red={:+.1} ca_blue={:+.1}",
                    optics.distortion,
                    optics.distortion_k2,
                    optics.vignette,
                    optics.vignette_midpoint,
                    optics.ca_red,
                    optics.ca_blue
                );
            }
            None => println!("No built-in lens profile matched (use manual sliders or a custom .json profile)."),
        }
        return Ok(());
    }
    println!("Built-in Lens Profiles ({}):", reg.all().len());
    println!("{:<22}  {:<38}  {}", "ID", "Name", "Focal Stops");
    println!("{}", "-".repeat(78));
    for p in reg.all() {
        let stops: Vec<String> = p.stops.iter().map(|s| format!("{:.1}mm", s.focal_mm)).collect();
        println!("{:<22}  {:<38}  {}", p.id, p.name, stops.join(", "));
    }
    Ok(())
}

fn preset_library(args: &Args) -> latent_render::PresetLibrary {
    let dir = args
        .flag(&["presets-dir"])
        .map(PathBuf::from)
        .unwrap_or_else(latent_render::default_presets_dir);
    latent_render::PresetLibrary::new(dir)
}

fn cmd_preset(args: &Args) -> Result<(), String> {
    let sub = args.positional.get(1).map(|s| s.as_str()).unwrap_or("list");
    let lib = preset_library(args);
    match sub {
        "list" => {
            let list = lib.list().map_err(|e| e.to_string())?;
            println!("Presets ({}, user dir: {}):", list.len(), lib.dir().display());
            println!("{:<22}  {:<12}  {:<22}  {}", "ID", "Category", "Name", "Fields");
            println!("{}", "-".repeat(82));
            for p in list {
                let fields = if p.fields.is_empty() {
                    "(all non-crop)".to_string()
                } else {
                    p.fields.join(", ")
                };
                println!("{:<22}  {:<12}  {:<22}  {}", p.id, p.category, p.name, fields);
            }
            Ok(())
        }
        "create" => {
            let name = args.positional(2)?;
            let target = args.positional(3)?;
            let library = args.open_library()?;
            let photo = resolve_photo(&library, &target)?;
            let params = library.edit(&photo.photo_id).map_err(|e| e.to_string())?;
            let id = latent_app::slugify_preset_id(&name);
            let category = args.flag(&["category"]).unwrap_or("User").to_string();
            let description = args.flag(&["description"]).unwrap_or("").to_string();
            let include_crop = args.boolean(&["include-crop"]);
            let include_optics = args.boolean(&["include-optics"]);
            let preset = latent_app::EditPreset::from_params(
                id,
                name,
                category,
                description,
                &params,
                include_crop,
                include_optics,
            );
            let saved = lib.save(&preset).map_err(|e| e.to_string())?;
            println!(
                "saved preset `{}` ({} field(s)) to {}",
                preset.id,
                preset.fields.len(),
                saved.display()
            );
            Ok(())
        }
        "apply" => {
            let preset_ref = args.positional(2)?;
            let target = args.positional(3)?;
            let preset = lib.resolve(&preset_ref).map_err(|e| e.to_string())?;
            let mut library = args.open_library()?;
            let photo = resolve_photo(&library, &target)?;
            let base = library.edit(&photo.photo_id).map_err(|e| e.to_string())?;
            let merged = preset.apply_to(&base);
            let rev = library
                .set_edit_from(&photo.photo_id, Some(&base), &merged)
                .map_err(|e| e.to_string())?;
            println!(
                "applied preset `{}` ({}) to {} -> committed revision {rev}",
                preset.id, preset.name, photo.file_name
            );
            Ok(())
        }
        "export" => {
            let id = args.positional(2)?;
            let out = PathBuf::from(
                args.flag(&["o", "out", "output"])
                    .ok_or("preset export requires -o <out.latentpreset>")?,
            );
            let p = lib.export(&id, &out).map_err(|e| e.to_string())?;
            println!("exported preset `{}` ({}) to {}", p.id, p.name, out.display());
            Ok(())
        }
        "import" => {
            let src = PathBuf::from(args.positional(2)?);
            let (p, dest) = lib.import(&src).map_err(|e| e.to_string())?;
            println!("imported preset `{}` ({}) -> {}", p.id, p.name, dest.display());
            Ok(())
        }
        "delete" => {
            let id = args.positional(2)?;
            lib.delete(&id).map_err(|e| e.to_string())?;
            println!("deleted user preset `{id}`");
            Ok(())
        }
        other => Err(format!(
            "unknown preset subcommand {other:?} (try list, create, apply, export, import, delete)"
        )),
    }
}

fn cmd_lut(args: &Args) -> Result<(), String> {
    let sub = args.positional.get(1).map(|s| s.as_str()).unwrap_or("inspect");
    if sub != "inspect" {
        return Err(format!("unknown lut subcommand {sub:?} (try `latent lut inspect <file>`)"));
    }
    let path = PathBuf::from(args.positional(2)?);
    let space_str = args.flag(&["lut-space"]).unwrap_or("srgb");
    let space = latent_app::LutColorSpace::parse(space_str).ok_or_else(|| {
        format!("unknown --lut-space {space_str:?} (try srgb, ap1-display, ap1-scene)")
    })?;
    let lut = latent_render::load_lut_file(&path, space).map_err(|e| e.to_string())?;
    println!("LUT valid: {}", path.display());
    println!("  format:      {}", lut.format.label());
    if let Some(ref t) = lut.title {
        println!("  title:       {t}");
    }
    println!("  grid size:   {} ({} entries)", lut.size(), lut.entry_count());
    println!("  color space: {}", lut.color_space.name());
    println!(
        "  domain:      [{:.4}, {:.4}, {:.4}] .. [{:.4}, {:.4}, {:.4}]",
        lut.domain_min[0],
        lut.domain_min[1],
        lut.domain_min[2],
        lut.domain_max[0],
        lut.domain_max[1],
        lut.domain_max[2],
    );
    let mid = lut.evaluate([0.5, 0.5, 0.5]);
    println!(
        "  probe(0.5):  [{:.4}, {:.4}, {:.4}]",
        mid[0], mid[1], mid[2]
    );
    Ok(())
}

fn recipe_library(args: &Args) -> latent_render::RecipeLibrary {
    let dir = args
        .flag(&["recipes-dir"])
        .map(PathBuf::from)
        .unwrap_or_else(latent_render::default_recipes_dir);
    latent_render::RecipeLibrary::new(dir)
}

fn cmd_recipe(args: &Args) -> Result<(), String> {
    let sub = args.positional.get(1).map(|s| s.as_str()).unwrap_or("list");
    let lib = recipe_library(args);
    match sub {
        "list" => {
            let list = lib.list().map_err(|e| e.to_string())?;
            println!("Export recipes ({}, user dir: {}):", list.len(), lib.dir().display());
            println!("{:<26}  {:<12}  {:<14}  {}", "ID", "Format", "Profile", "Name");
            println!("{}", "-".repeat(86));
            for r in list {
                let fmt = match r.container {
                    latent_render::RecipeContainer::Jpeg { quality } => format!("JPEG q{quality}"),
                    latent_render::RecipeContainer::Tiff8 => "TIFF 8-bit".to_string(),
                    latent_render::RecipeContainer::Tiff16 => "TIFF 16-bit".to_string(),
                };
                println!(
                    "{:<26}  {:<12}  {:<14}  {}",
                    r.id,
                    fmt,
                    r.profile.to_export_profile().label(),
                    r.name
                );
            }
            Ok(())
        }
        "show" => {
            let id_or_path = args.positional(2)?;
            let r = lib.resolve(&id_or_path).map_err(|e| e.to_string())?;
            let json = r.to_json_pretty().map_err(|e| e.to_string())?;
            println!("{json}");
            Ok(())
        }
        "export" => {
            let id = args.positional(2)?;
            let out = PathBuf::from(
                args.flag(&["o", "out", "output"])
                    .ok_or("recipe export requires -o <out.json>")?,
            );
            let r = lib.export(&id, &out).map_err(|e| e.to_string())?;
            println!("exported recipe `{}` ({}) to {}", r.id, r.name, out.display());
            Ok(())
        }
        "import" => {
            let src = PathBuf::from(args.positional(2)?);
            let (r, dest) = lib.import(&src).map_err(|e| e.to_string())?;
            println!("imported recipe `{}` ({}) -> {}", r.id, r.name, dest.display());
            Ok(())
        }
        "delete" => {
            let id = args.positional(2)?;
            lib.delete(&id).map_err(|e| e.to_string())?;
            println!("deleted user recipe `{id}`");
            Ok(())
        }
        other => Err(format!(
            "unknown recipe subcommand {other:?} (try list, show, export, import, delete)"
        )),
    }
}

fn cmd_batch_export(args: &Args) -> Result<(), String> {
    let recipe_ref = args.positional(1)?;
    let dest_dir = PathBuf::from(
        args.flag(&["dest", "o", "out"])
            .ok_or("batch-export requires --dest <dir>")?,
    );
    let rlib = recipe_library(args);
    let mut recipe = rlib.resolve(&recipe_ref).map_err(|e| e.to_string())?;

    if let Some(conflict) = args.flag(&["conflict"]) {
        recipe.conflict_policy = latent_render::ExportConflictPolicy::parse(conflict)
            .ok_or_else(|| {
                format!(
                    "unknown --conflict {conflict:?} (try fail, skip, auto-suffix, overwrite)"
                )
            })?;
    }
    if let Some(edge_str) = args.flag(&["max-edge"]) {
        let px: u32 = edge_str
            .parse()
            .map_err(|_| format!("invalid --max-edge {edge_str:?}"))?;
        recipe.resize = latent_render::ResizeSpec::LongEdge {
            px,
            allow_upscale: false,
        };
    }
    if let Some(wm_text) = args.flag(&["watermark"]) {
        recipe.watermark = Some(latent_render::WatermarkSpec {
            text: wm_text.to_string(),
            ..Default::default()
        });
    }
    let seq_start: u32 = match args.flag(&["seq-start"]) {
        Some(s) => s
            .parse()
            .map_err(|_| format!("invalid --seq-start {s:?}"))?,
        None => 1,
    };

    let library = args.open_library()?;
    let photo_ids: Vec<latent_core::PhotoId> = if args.boolean(&["all"]) {
        library
            .photos(latent_app::SortOrder::FileNameAsc)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|p| p.photo_id)
            .collect()
    } else {
        let targets = &args.positional[2..];
        if targets.is_empty() {
            return Err("batch-export requires --all or one or more <id|file> targets".to_string());
        }
        let mut ids = Vec::with_capacity(targets.len());
        for t in targets {
            let p = resolve_photo(&library, t)?;
            ids.push(p.photo_id);
        }
        ids
    };

    let report = library
        .batch_export(&photo_ids, &dest_dir, &recipe, seq_start)
        .map_err(|e| e.to_string())?;

    println!(
        "batch export `{}` -> {}: {} exported, {} skipped, {} failed (of {})",
        report.recipe_id,
        dest_dir.display(),
        report.exported,
        report.skipped,
        report.failed,
        report.total
    );
    for item in &report.items {
        match &item.outcome {
            latent_app::BatchExportOutcome::Exported(r) => {
                println!(
                    "  [ok]   {} -> {} ({}x{}, {} bytes)",
                    item.file_name,
                    r.path.display(),
                    r.width,
                    r.height,
                    r.bytes
                );
            }
            latent_app::BatchExportOutcome::SkippedConflict(p) => {
                println!("  [skip] {} (exists: {})", item.file_name, p.display());
            }
            latent_app::BatchExportOutcome::Failed(msg) => {
                println!("  [fail] {}: {msg}", item.file_name);
            }
        }
    }
    if report.failed > 0 {
        return Err(format!("{} batch export item(s) failed", report.failed));
    }
    Ok(())
}

/// Load a PNG directly or render a RAW file through Latent's pipeline so `latent compare`
/// and `latent baseline` work uniformly on PNGs and RAWs.
fn load_or_render_image(
    path: &Path,
    args: &Args,
) -> Result<(latent_core::image::ImageRgb8, String), String> {
    let is_png = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("png"))
        .unwrap_or(false);
    if is_png {
        let img = latent_render::load_png_rgb8(path).map_err(|e| e.to_string())?;
        return Ok((img, format!("PNG ({})", path.display())));
    }
    let display = match args.display_icc()? {
        Some(bytes) => {
            latent_color::DisplayProfile::from_display_icc(bytes).map_err(|e| e.to_string())?
        }
        None => latent_color::DisplayProfile::srgb_fallback(),
    };
    let req = render_request(args)?;
    let opts = latent_render::RenderOptions {
        decode: req.decode,
        exposure_mode: req.exposure_mode,
        exposure_stops: req.exposure_stops,
        intent: req.intent,
        precision: req.precision,
        edits: req.edits_override.unwrap_or_default(),
        mode: req.mode,
        soft_highlights: req.soft_highlights,
    };
    let rendered = latent_render::render(path, &display, &opts).map_err(|e| e.to_string())?;
    let desc = format!(
        "{} ({}, {:?}, {})",
        rendered.report.metadata.decoder,
        opts.decode.demosaic.name(),
        opts.decode.highlight,
        rendered.report.display_profile
    );
    Ok((rendered.image, desc))
}

fn cmd_compare(args: &Args) -> Result<(), String> {
    let ref_path = PathBuf::from(args.positional(1)?);
    let cand_path = PathBuf::from(args.positional(2)?);
    let (ref_img, ref_desc) = load_or_render_image(&ref_path, args)?;
    let (cand_img, cand_desc) = load_or_render_image(&cand_path, args)?;

    let metrics = latent_render::compare_images(&ref_img, &cand_img).map_err(|e| e.to_string())?;

    let amp: f32 = match args.flag(&["amp", "amplification"]) {
        Some(s) => s
            .parse()
            .map_err(|_| format!("invalid --amp {s:?}"))?,
        None => 8.0,
    };

    if let Some(sbs_out) = args.flag(&["side-by-side", "sbs"]) {
        let sbs = latent_render::render_side_by_side(&ref_img, &cand_img, 2)
            .map_err(|e| e.to_string())?;
        latent_render::write_png_rgb8(&sbs, Path::new(sbs_out)).map_err(|e| e.to_string())?;
    }
    if let Some(diff_out) = args.flag(&["diff"]) {
        let heat = latent_render::render_diff_heatmap(&ref_img, &cand_img, amp)
            .map_err(|e| e.to_string())?;
        latent_render::write_png_rgb8(&heat, Path::new(diff_out)).map_err(|e| e.to_string())?;
    }
    if let Some(tri_out) = args.flag(&["triptych"]) {
        let tri = latent_render::render_triptych(&ref_img, &cand_img, amp, 2)
            .map_err(|e| e.to_string())?;
        latent_render::write_png_rgb8(&tri, Path::new(tri_out)).map_err(|e| e.to_string())?;
    }

    let mut tol = latent_render::ComparisonTolerance::default();
    if let Some(s) = args.flag(&["max-diff"]) {
        tol.max_abs_diff = Some(s.parse().map_err(|_| format!("invalid --max-diff {s:?}"))?);
    }
    if let Some(s) = args.flag(&["min-psnr"]) {
        tol.min_psnr_db = Some(s.parse().map_err(|_| format!("invalid --min-psnr {s:?}"))?);
    }
    if let Some(s) = args.flag(&["min-ssim"]) {
        tol.min_ssim = Some(s.parse().map_err(|_| format!("invalid --min-ssim {s:?}"))?);
    }
    if let Some(s) = args.flag(&["max-de"]) {
        tol.max_delta_e_mean = Some(s.parse().map_err(|_| format!("invalid --max-de {s:?}"))?);
    }
    let check = tol.check(&metrics);

    if args.boolean(&["json"]) {
        let json = serde_json::to_string_pretty(&metrics).map_err(|e| e.to_string())?;
        println!("{json}");
    } else {
        println!("Reference: {ref_desc}");
        println!("Candidate: {cand_desc}");
        println!(
            "Size:      {}x{} ({} pixels)",
            metrics.width, metrics.height, metrics.pixel_count
        );
        println!(
            "Max diff:  {} (R={}, G={}, B={})",
            metrics.max_abs_diff,
            metrics.channel_max_abs_diff[0],
            metrics.channel_max_abs_diff[1],
            metrics.channel_max_abs_diff[2]
        );
        println!(
            "Mean diff: {:.4} (R={:.4}, G={:.4}, B={:.4})",
            metrics.mean_abs_diff,
            metrics.channel_mean_abs_diff[0],
            metrics.channel_mean_abs_diff[1],
            metrics.channel_mean_abs_diff[2]
        );
        println!("RMSE:      {:.4}", metrics.rmse);
        println!("PSNR:      {}", metrics.psnr_display());
        println!("SSIM:      {:.6}", metrics.ssim);
        println!(
            "Delta-E76: mean {:.4} | p99 {:.4} | max {:.4}",
            metrics.delta_e76_mean, metrics.delta_e76_p99, metrics.delta_e76_max
        );
        println!(
            "Outliers:  >1 lvl: {:.3}% | >2 lvl: {:.3}% | >4 lvl: {:.3}%",
            metrics.pct_pixels_over_1, metrics.pct_pixels_over_2, metrics.pct_pixels_over_4
        );
    }

    if !check.passed {
        return Err(format!(
            "comparison tolerance failed:\n  - {}",
            check.failures.join("\n  - ")
        ));
    }
    Ok(())
}

fn cmd_baseline(args: &Args) -> Result<(), String> {
    let sub = args.positional.get(1).map(|s| s.as_str()).unwrap_or("");
    match sub {
        "create" => {
            let src_path = PathBuf::from(args.positional(2)?);
            let out_path = PathBuf::from(
                args.flag(&["o", "out", "output"])
                    .ok_or("baseline create requires -o <baseline.json>")?,
            );
            let (rendered, pipeline_desc) = load_or_render_image(&src_path, args)?;
            let ref_img = match args.flag(&["ref-png", "ref"]) {
                Some(p) => Some(latent_render::load_png_rgb8(Path::new(p)).map_err(|e| e.to_string())?),
                None => None,
            };
            let headroom: f64 = match args.flag(&["headroom"]) {
                Some(s) => s
                    .parse()
                    .map_err(|_| format!("invalid --headroom {s:?}"))?,
                None => 0.15,
            };
            let source_name = src_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
                .to_string();
            let label = args
                .flag(&["label"])
                .map(|s| s.to_string())
                .unwrap_or_else(|| source_name.clone());

            let baseline = latent_render::ReferenceBaseline::from_render(
                label,
                source_name,
                pipeline_desc,
                &rendered,
                ref_img.as_ref(),
                headroom,
            )
            .map_err(|e| e.to_string())?;
            baseline.write_file(&out_path).map_err(|e| e.to_string())?;
            println!(
                "wrote reference baseline `{}` ({}x{}, blake3 {}…) -> {}",
                baseline.label,
                baseline.width,
                baseline.height,
                &baseline.pixel_blake3[..12],
                out_path.display()
            );
            Ok(())
        }
        "verify" => {
            let baseline_path = PathBuf::from(args.positional(2)?);
            let cand_path = PathBuf::from(args.positional(3)?);
            let baseline = latent_render::ReferenceBaseline::read_file(&baseline_path)
                .map_err(|e| e.to_string())?;
            let (cand_img, _) = load_or_render_image(&cand_path, args)?;
            let ref_img = match args.flag(&["ref-png", "ref"]) {
                Some(p) => Some(latent_render::load_png_rgb8(Path::new(p)).map_err(|e| e.to_string())?),
                None => None,
            };

            let v = baseline
                .verify_against_image(&cand_img, ref_img.as_ref())
                .map_err(|e| e.to_string())?;

            if let Some(ref ref_i) = ref_img {
                if let Some(tri_out) = args.flag(&["triptych"]) {
                    let tri = latent_render::render_triptych(ref_i, &cand_img, 8.0, 2)
                        .map_err(|e| e.to_string())?;
                    latent_render::write_png_rgb8(&tri, Path::new(tri_out))
                        .map_err(|e| e.to_string())?;
                }
                if let Some(diff_out) = args.flag(&["diff"]) {
                    let heat = latent_render::render_diff_heatmap(ref_i, &cand_img, 8.0)
                        .map_err(|e| e.to_string())?;
                    latent_render::write_png_rgb8(&heat, Path::new(diff_out))
                        .map_err(|e| e.to_string())?;
                }
            }

            if v.passed {
                println!(
                    "PASS `{}` ({}x{}, exact_hash={})",
                    baseline.label, baseline.width, baseline.height, v.exact_hash_match
                );
                if let Some(m) = v.metrics {
                    println!(
                        "  max_diff={} | PSNR={} | SSIM={:.6} | dE76 mean={:.4} p99={:.4}",
                        m.max_abs_diff,
                        m.psnr_display(),
                        m.ssim,
                        m.delta_e76_mean,
                        m.delta_e76_p99
                    );
                }
                Ok(())
            } else {
                Err(format!(
                    "baseline `{}` FAILED:\n  - {}",
                    baseline.label,
                    v.failures.join("\n  - ")
                ))
            }
        }
        other => Err(format!(
            "unknown baseline subcommand {other:?} (try create, verify)"
        )),
    }
}

fn render_request(args: &Args) -> Result<RenderRequest, String> {
    let default_demosaic = if args.boolean(&["half"]) { "fast" } else { "ahd" };
    let demosaic_str = args.flag(&["demosaic"]).unwrap_or(default_demosaic);
    let demosaic = Demosaic::parse(demosaic_str).ok_or_else(|| {
        format!(
            "unknown demosaic {demosaic_str:?} (try fast, vng, ppg, ahd, dcb, dht, aahd, best)"
        )
    })?;
    let highlight = args.highlight()?;
    let green_matching = args.boolean(&["green-matching"]);
    let intent = match args.flag(&["intent"]).unwrap_or("relative") {
        "relative" => RenderIntent::RelativeColorimetric,
        "perceptual" => RenderIntent::Perceptual,
        "absolute" => RenderIntent::AbsoluteColorimetric,
        other => return Err(format!("unknown intent {other:?} (try relative, perceptual, absolute)")),
    };
    let exposure_mode = match args.flag(&["ref-white"]) {
        Some(v) => ExposureMode::Fixed(
            v.parse::<f32>()
                .map_err(|_| format!("--ref-white expects a number, got {v:?}"))?,
        ),
        None => ExposureMode::Auto,
    };

    let half = args.boolean(&["half"]);
    let precision = if args.boolean(&["high-precision", "high"]) {
        latent_app::DisplayPrecision::High
    } else {
        latent_app::DisplayPrecision::Display8
    };
    let mode = if args.boolean(&["gpu"]) {
        latent_render::RenderMode::Gpu
    } else {
        latent_render::RenderMode::Cpu
    };
    Ok(RenderRequest {
        precision,
        // `--half` and an explicit `--demosaic` compose: the flag halves the resolution and
        // the demosaic choice is whatever was asked for, defaulting to the fast one when
        // half size is requested and AHD otherwise.
        decode: DecodeOptions {
            output_space: OutputSpace::ProPhotoLinear,
            demosaic,
            half_size: half,
            highlight,
            green_matching,
            ..DecodeOptions::default()
        },
        exposure_stops: 0.0,
        exposure_mode,
        intent,
        edits_override: edit_overrides(args)?,
        mode,
        max_edge: None,
        soft_highlights: args.boolean(&["soft-highlights"]),
    })
}

/// Edit overrides from the command line, or `None` when none were given (meaning "use the
/// photo's stored edits").
fn edit_overrides(args: &Args) -> Result<Option<latent_app::EditParams>, String> {
    let names = [
        "look",
        "exposure",
        "temperature",
        "tint",
        "contrast",
        "highlights",
        "shadows",
        "whites",
        "blacks",
        "levels",
        "curve-luma",
        "curve-r",
        "curve-g",
        "curve-b",
        "hsl",
        "saturation",
        "clarity",
        "sharpen",
        "sharpen-radius",
        "sharpen-threshold",
        "luma-nr",
        "chroma-nr",
        "lens-profile",
        "distortion",
        "distortion-k2",
        "vignette",
        "vignette-midpoint",
        "ca-red",
        "ca-blue",
        "defringe-purple",
        "defringe-green",
        "crop",
    ];
    if !names.iter().any(|n| args.flag(&[n]).is_some()) {
        return Ok(None);
    }
    let mut e = latent_app::EditParams::default();
    apply_edit_flags(args, &mut e)?;
    Ok(Some(e.sanitised()))
}

// ---------------------------------------------------------------------------
// Output helpers
// ---------------------------------------------------------------------------

fn write_png(path: &Path, image: &ImageRgb8, sixteen_bit: bool) -> Result<(), String> {
    let file = fs::File::create(path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    let w = std::io::BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, image.width(), image.height());
    // Must be set explicitly: the encoder defaults to grayscale and will reject RGB data.
    encoder.set_color(png::ColorType::Rgb);
    if sixteen_bit {
        // 16-bit output is a straight 8->16 bit expansion of the same display-referred
        // values. It is not extra precision recovered from the RAW: the display transform
        // already quantised to 8 bits. Saying otherwise would overstate what this writes.
        encoder.set_depth(png::BitDepth::Sixteen);
        let bytes: Vec<u8> = image
            .data()
            .iter()
            // PNG stores 16-bit samples big-endian.
            .flat_map(|&b| (u16::from(b) * 257).to_be_bytes())
            .collect();
        encoder
            .write_header()
            .and_then(|mut w| w.write_image_data(&bytes))
            .map_err(|e| format!("cannot write 16-bit PNG: {e}"))?;
    } else {
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .and_then(|mut w| w.write_image_data(image.data()))
            .map_err(|e| format!("cannot write PNG: {e}"))?;
    }
    Ok(())
}

fn sample_rss() -> String {
    // `ps` is present on every macOS and avoids adding a libc dependency just to read one
    // number. Failure is reported honestly rather than shown as zero.
    let pid = std::process::id();
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout).trim().to_string();
            match text.parse::<u64>() {
                Ok(kb) => format!("{:.1} MB RSS", kb as f64 / 1024.0),
                Err(_) => format!("RSS unavailable (ps returned {text:?})"),
            }
        }
        _ => "RSS unavailable (ps failed)".to_string(),
    }
}

fn format_unix(t: i64) -> String {
    // Days-and-seconds civil-from-days conversion, so the CLI does not need a date crate.
    // Only used for display; the catalog stores Unix seconds verbatim.
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to (year, month, day).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let kept: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{kept}…")
    }
}
