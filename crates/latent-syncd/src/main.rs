//! `latent-syncd` — the Mac-side sync endpoint and its management CLI.
//!
//! Every command goes through the application API (`latent_app::Library`) or the sync
//! store's API; nothing here writes SQL. Run `latent-syncd help` for usage.

use latent_app::HighlightMode;
use latent_edit::{EditParams, Field};
use latent_sync::channel::{device_id, fingerprint, Identity};
use latent_sync::server::{serve, Faults, ServerConfig};
use latent_sync::server_store::ServerStore;
use latent_syncd::{Paths, ShareReport};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

const USAGE: &str = "latent-syncd — Latent Mac sync endpoint (LAN only, paired devices only)

USAGE: latent-syncd [--catalog FILE] [--assets DIR] [--state DIR] [--highlight MODE] <command> [args]

--highlight clip | unclip | blend | reconstruct[:3..9] | raw (default: clip) applies to
import thumbnails, share, share-all and render-full. raw = experimental RAW-domain
reconstruction. An existing smart preview keeps its mode until the photo is shared again.

Catalog
  import <folder>                       add RAW originals in place (read-only)
  share <photo>... [--long-edge N]      build smart previews and share with paired devices
                                        (<photo> = id, unique id prefix or file name)
  share-all [--long-edge N]             share every catalog photo
  unshare <asset>                       stop sharing (edits and history are kept)
  assets                                list shared assets with revision and edits

Pairing and devices
  serve [--port N] [--name NAME] [--no-bonjour]
                                        run the endpoint (Ctrl-C to stop)
  pending                               list pairing requests waiting for approval
  approve <request-id> <code>           enter both values shown on the iPhone
  deny <request-id>                     refuse a pairing request
  devices                               list devices (authorized / revoked)
  revoke <device>                       revoke a device (id or prefix); effective immediately
  identity                              show this Mac's sync key fingerprint

Edits (the Mac side of two-way sync)
  edits <asset>                         current params, revision and full history
  edit <asset> field=value...           edit on the Mac (exposure, temperature, tint,
                                        contrast, saturation, crop=x,y,w,h)
  conflicts [--all]                     preserved same-field conflicts
  resolve <conflict> keep-mac|take-device
  render <asset> -o out.png [--max N]   render synced edits on the smart preview (sRGB PNG)
  render-full <asset> -o out.png        render synced edits from the ORIGINAL at full size
";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut paths = Paths::default();
    let take = |args: &mut Vec<String>, flag: &str| -> Option<String> {
        let i = args.iter().position(|a| a == flag)?;
        if i + 1 >= args.len() {
            return None;
        }
        args.remove(i);
        Some(args.remove(i))
    };
    if let Some(v) = take(&mut args, "--catalog") {
        paths.catalog = PathBuf::from(v);
        paths.state = latent_app::editing::default_sync_dir(&paths.catalog);
    }
    if let Some(v) = take(&mut args, "--assets") {
        paths.assets = PathBuf::from(v);
    }
    if let Some(v) = take(&mut args, "--state") {
        paths.state = PathBuf::from(v);
    }
    let highlight = match take(&mut args, "--highlight") {
        Some(v) => HighlightMode::parse(&v),
        None if args.iter().any(|a| a == "--highlight") => None,
        None => Some(HighlightMode::default()),
    };
    let Some(highlight) = highlight else {
        eprintln!("error: --highlight needs clip, unclip, blend, reconstruct, reconstruct:3..9 or raw");
        return ExitCode::FAILURE;
    };
    if args.is_empty() || args[0] == "help" || args[0] == "--help" {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if let Err(e) = latent_sync::create_state_dir(&paths.state) {
        eprintln!("error: cannot create {}: {e}", paths.state.display());
        return ExitCode::FAILURE;
    }
    match run(&paths, highlight, &mut args, take) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn store(p: &Paths) -> Result<ServerStore, String> {
    ServerStore::open(&p.store()).map_err(|e| e.to_string())
}

fn identity(p: &Paths) -> Result<Identity, String> {
    // On macOS the static key lives in the Keychain (P3-9); elsewhere in sync.sqlite.
    let s = store(p)?;
    let hex = s.identity_hex(|| Identity::generate().to_hex()).map_err(|e| e.to_string())?;
    Identity::from_hex(&hex).ok_or_else(|| "stored identity is malformed".to_string())
}

fn library(p: &Paths, highlight: HighlightMode) -> Result<latent_app::Library, String> {
    let mut lib = latent_app::Library::open_with_edit_store(&p.catalog, &p.assets, None, &p.store()).map_err(|e| e.to_string())?;
    lib.set_highlight_mode(highlight);
    Ok(lib)
}

fn asset_id(s: &ServerStore, needle: &str) -> Result<String, String> {
    let m: Vec<_> = s
        .assets()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|a| a.asset_id.starts_with(needle) || a.file_name == needle)
        .collect();
    match m.len() {
        1 => Ok(m[0].asset_id.clone()),
        0 => Err(format!("no shared asset matches `{needle}`")),
        n => Err(format!("{n} assets match `{needle}`")),
    }
}

fn print_share(r: &ShareReport) {
    println!(
        "shared {} ({})  preview {}x{} from {}x{}  {:.2} MB  decode {} ms, encode {} ms, reference white {:.4}",
        &r.asset_id[..12],
        r.file_name,
        r.preview.0,
        r.preview.1,
        r.source.0,
        r.source.1,
        r.bytes as f64 / 1e6,
        r.decode_ms,
        r.encode_ms,
        r.reference_white
    );
}

fn parse_change(kv: &str) -> Result<(Field, serde_json::Value), String> {
    let (k, v) = kv.split_once('=').ok_or_else(|| format!("expected field=value, got `{kv}`"))?;
    let f = Field::parse(k).ok_or_else(|| format!("unknown field `{k}`"))?;
    let val = if f == Field::Look {
        serde_json::json!(v.trim())
    } else if f == Field::Crop {
        let n: Vec<f64> = v.split(',').map(|x| x.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|e| e.to_string())?;
        if n.len() != 4 {
            return Err("crop=x,y,w,h (fractions of the frame)".into());
        }
        serde_json::json!({"x": n[0], "y": n[1], "w": n[2], "h": n[3]})
    } else if matches!(f, Field::Levels | Field::Curves | Field::Hsl) {
        serde_json::from_str::<serde_json::Value>(v)
            .map_err(|e| format!("{k} expects JSON: {e}"))?
    } else {
        serde_json::json!(v.parse::<f64>().map_err(|e| format!("{k}: {e}"))?)
    };
    Ok((f, val))
}

fn run(p: &Paths, highlight: HighlightMode, args: &mut Vec<String>, take: impl Fn(&mut Vec<String>, &str) -> Option<String>) -> Result<(), String> {
    let cmd = args.remove(0);
    match cmd.as_str() {
        "import" => {
            let dir = args.first().ok_or("import <folder>")?;
            let mut lib = library(p, highlight)?;
            let r = lib.import_folder(std::path::Path::new(dir), &latent_app::ImportOptions::default()).map_err(|e| e.to_string())?;
            println!("{}", r.summary());
        }
        "share" | "share-all" => {
            let long_edge = take(args, "--long-edge").map(|v| v.parse::<u32>()).transpose().map_err(|e| e.to_string())?;
            let long_edge = long_edge.unwrap_or(latent_smartpreview::DEFAULT_LONG_EDGE);
            let mut lib = library(p, highlight)?;
            let needles: Vec<String> = if cmd == "share-all" {
                lib.photos(latent_app::SortOrder::ImportOrderAsc).map_err(|e| e.to_string())?.iter().map(|x| x.photo_id.to_hex()).collect()
            } else {
                args.clone()
            };
            if needles.is_empty() {
                return Err("share <photo>...".into());
            }
            let mut failed = 0;
            for n in &needles {
                match latent_syncd::share_photo(p, &mut lib, n, long_edge) {
                    Ok(r) => print_share(&r),
                    Err(e) => {
                        failed += 1;
                        eprintln!("not shared: {n}: {e}");
                    }
                }
            }
            if failed > 0 {
                return Err(format!("{failed} of {} photos could not be shared", needles.len()));
            }
        }
        "unshare" => {
            let mut s = store(p)?;
            let id = asset_id(&s, args.first().ok_or("unshare <asset>")?)?;
            s.unshare_asset(&id).map_err(|e| e.to_string())?;
            println!("unshared {id}");
        }
        "assets" => {
            let s = store(p)?;
            println!("{:<12}  {:<6} {:<16} {:>9} {:>4}  params", "asset", "shared", "file", "preview", "rev");
            for a in s.assets().map_err(|e| e.to_string())? {
                println!(
                    "{:<12}  {:<6} {:<16} {:>4}x{:<4} {:>4}  {}",
                    &a.asset_id[..12],
                    a.shared,
                    a.file_name,
                    a.preview_width,
                    a.preview_height,
                    a.revision,
                    a.params
                );
            }
        }
        "identity" => {
            let id = identity(p)?;
            println!("server id   {}\nfingerprint {}", device_id(&id.public), id.fingerprint());
        }
        "serve" => {
            let port: u16 = take(args, "--port").map(|v| v.parse()).transpose().map_err(|e: std::num::ParseIntError| e.to_string())?.unwrap_or(latent_sync::protocol::DEFAULT_PORT);
            let name = take(args, "--name");
            let no_bonjour = args.iter().any(|a| a == "--no-bonjour");
            let id = identity(p)?;
            let s = store(p)?;
            if let Some(n) = &name {
                s.set_server_name(n).map_err(|e| e.to_string())?;
            } else if s.server_name().map_err(|e| e.to_string())? == "Latent on Mac" {
                let host = std::process::Command::new("scutil").args(["--get", "ComputerName"]).output().ok()
                    .and_then(|o| String::from_utf8(o.stdout).ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                if let Some(h) = host {
                    s.set_server_name(&format!("Latent on {h}")).map_err(|e| e.to_string())?;
                }
            }
            let server_name = s.server_name().map_err(|e| e.to_string())?;
            let listener = std::net::TcpListener::bind(("0.0.0.0", port)).map_err(|e| format!("bind port {port}: {e}"))?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            let _ad = if no_bonjour {
                None
            } else {
                Some(latent_syncd::bonjour::advertise(&server_name, port, &id.fingerprint())?)
            };
            println!(
                "{server_name}: listening on port {port} (LAN peers only){}\nfingerprint {}\nshared assets: {}  authorised devices: {}",
                if no_bonjour { "" } else { ", advertised via Bonjour as _latent-sync._tcp" },
                id.fingerprint(),
                s.assets().map_err(|e| e.to_string())?.iter().filter(|a| a.shared).count(),
                s.devices().map_err(|e| e.to_string())?.iter().filter(|d| d.status == "authorized").count()
            );
            let cfg = Arc::new(ServerConfig {
                identity: id,
                store_path: p.store(),
                pairing_timeout: Duration::from_secs(300),
                log: Box::new(|m| {
                    let t = latent_sync::server_store::now_unix();
                    println!("[{t}] {m}");
                }),
                faults: Faults::default(),
            });
            serve(listener, cfg, Arc::new(AtomicBool::new(false))).map_err(|e| e.to_string())?;
        }
        "pending" => {
            let s = store(p)?;
            let v = s.pending_pairings().map_err(|e| e.to_string())?;
            if v.is_empty() {
                println!("no pending pairing requests");
            }
            for r in v {
                println!("#{}  \"{}\"  device {}  (approve with the code shown on that device)", r.id, r.device_name, &r.device_id[..8]);
            }
        }
        "approve" => {
            let [request, code] = args.as_slice() else {
                return Err("approve <request-id> <six-digit code shown on the iPhone>".into());
            };
            let id = request.trim_start_matches('#').parse().map_err(|_| "invalid request ID")?;
            let r = store(p)?.approve(id, code).map_err(|e| e.to_string())?;
            println!("approved \"{}\" (device {})", r.device_name, &r.device_id[..8]);
        }
        "deny" => {
            let id: i64 = args.first().ok_or("deny <request-id>")?.trim_start_matches('#').parse().map_err(|e: std::num::ParseIntError| e.to_string())?;
            store(p)?.deny(id).map_err(|e| e.to_string())?;
            println!("denied #{id}");
        }
        "devices" => {
            for d in store(p)?.devices().map_err(|e| e.to_string())? {
                let pk = latent_sync::channel::unhex(&d.public_key).unwrap_or_default();
                println!("{}  {:<10} {:<24} key {}  last seen {:?}", &d.device_id[..12], d.status, d.name, fingerprint(&pk), d.last_seen);
            }
        }
        "revoke" => {
            let d = store(p)?.revoke(args.first().ok_or("revoke <device>")?).map_err(|e| e.to_string())?;
            println!("revoked \"{}\" ({}); its next request is refused", d.name, &d.device_id[..12]);
        }
        "edits" => {
            let s = store(p)?;
            let id = asset_id(&s, args.first().ok_or("edits <asset>")?)?;
            let (params, rev) = s.edit_state(&id).map_err(|e| e.to_string())?;
            println!("asset {id} revision {rev}\n{}", params.to_json());
            for (r, js, origin) in s.history(&id).map_err(|e| e.to_string())? {
                println!("  rev {r:>3}  {origin:<34} {js}");
            }
        }
        "edit" => {
            let mut s = store(p)?;
            let id = asset_id(&s, args.first().ok_or("edit <asset> field=value...")?)?;
            let changes: Vec<_> = args[1..].iter().map(|kv| parse_change(kv)).collect::<Result<_, _>>()?;
            let rev = s.apply_local_edit(&id, &changes).map_err(|e| e.to_string())?;
            println!("asset {} now at revision {rev}: {}", &id[..12], s.edit_state(&id).map_err(|e| e.to_string())?.0.to_json());
        }
        "conflicts" => {
            let all = args.iter().any(|a| a == "--all");
            let v = store(p)?.all_conflicts(!all).map_err(|e| e.to_string())?;
            if v.is_empty() {
                println!("no {}conflicts", if all { "" } else { "open " });
            }
            for c in v {
                println!(
                    "#{}  {}  asset {}  {}: Mac {} (rev {}, by {})  vs device {}",
                    c.conflict_id, c.state, &c.asset_id[..12], c.field, c.server_value, c.server_revision, c.server_origin, c.incoming_value
                );
            }
        }
        "resolve" => {
            let id: i64 = args.first().ok_or("resolve <conflict> keep-mac|take-device")?.trim_start_matches('#').parse().map_err(|e: std::num::ParseIntError| e.to_string())?;
            let take_device = match args.get(1).map(|s| s.as_str()) {
                Some("keep-mac") => false,
                Some("take-device") => true,
                _ => return Err("resolve <conflict> keep-mac|take-device".into()),
            };
            store(p)?.resolve_on_mac(id, take_device).map_err(|e| e.to_string())?;
            println!("resolved #{id}");
        }
        "render" | "render-full" => {
            let out = take(args, "-o").ok_or("-o out.png is required")?;
            let max: u32 = take(args, "--max").map(|v| v.parse()).transpose().map_err(|e: std::num::ParseIntError| e.to_string())?.unwrap_or(2560);
            let s = store(p)?;
            let id = asset_id(&s, args.first().ok_or("render <asset> -o out.png")?)?;
            let (params, rev) = s.edit_state(&id).map_err(|e| e.to_string())?;
            let t = std::time::Instant::now();
            let r = if cmd == "render" {
                let (path, _, _) = s.preview_file(&id).map_err(|e| e.to_string())?.ok_or("asset is not shared")?;
                latent_syncd::render_preview(&path, &params, max)?
            } else {
                let lib = library(p, highlight)?;
                let photo = latent_syncd::find_photo(&lib, &id)?;
                latent_syncd::render_full(&photo.path, &params, highlight)?
            };
            latent_syncd::write_png(std::path::Path::new(&out), &r)?;
            println!(
                "{} {}x{} sRGB, revision {rev}, {} ms -> {out}{}",
                if cmd == "render" { "smart-preview render" } else { "full-resolution render from the original" },
                r.width,
                r.height,
                t.elapsed().as_millis(),
                if params == EditParams::default() { " (no edits)" } else { "" }
            );
        }
        other => return Err(format!("unknown command `{other}`; see `latent-syncd help`")),
    }
    Ok(())
}
