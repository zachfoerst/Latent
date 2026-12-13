//! P2-8 import modes, folder organisation, rename templates, sidecar preservation,
//! verified copy/move transfers, live import preview, and post-import batch renaming.
//!
//! Safety invariants enforced by this module (spec §7):
//! - `AddInPlace` is the default and never writes, moves, or renames originals.
//! - `Copy` and `Managed` never modify or delete source files.
//! - `Move` requires explicit consent (`allow_delete_source = true`), copies the RAW and
//!   every associated sidecar to a temporary sibling file, re-reads each destination file
//!   from disk to verify its BLAKE3 hash matches the source, places the files without
//!   overwriting any existing file, commits the catalog row, and only then removes the
//!   verified source files.
//! - Neither import nor batch rename ever silently overwrites an existing file.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use latent_catalog::ImportMode;
use latent_core::error::{Error, Result};
use latent_core::meta::SourceMetadata;
use latent_core::{hash_file, ContentHash, PhotoId};
use latent_render::{identify, looks_like_raw, RawFileInfo};

use crate::{default_data_dir, ImportFailure, ImportOptions, Library};

/// File extensions treated as sidecars associated with a RAW photograph.
pub const KNOWN_SIDECAR_EXTENSIONS: &[&str] = &[
    "xmp", "dop", "pp3", "cos", "aae", "thm", "arp", "on1", "nksc",
];

/// Streaming copy chunk size (256 KiB).
const COPY_BUF_BYTES: usize = 256 * 1024;

/// Monotonic counter so temporary files created within the same process never collide.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Default root folder for [`ImportMode::Managed`] originals.
///
/// Lives inside [`default_data_dir`] (so `LATENT_DATA_DIR` isolates tests and portable
/// sessions automatically).
pub fn default_managed_originals_dir() -> PathBuf {
    default_data_dir().join("Originals")
}

/// How destination subfolders are organised during Copy, Move, or Managed import.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FolderOrganization {
    /// Place all files directly in the destination root folder.
    #[default]
    Flat,
    /// Preserve the source folder's relative directory structure under the destination.
    PreserveRelative,
    /// Organise into `YYYY/YYYY-MM-DD` (capture date, falling back to file mtime or `undated`).
    ByDateYmd,
    /// Organise into `YYYY/MM` (capture date, falling back to file mtime or `undated`).
    ByDateYm,
    /// Organise into `{project}` (falling back to `unsorted` if project is blank).
    ByProject,
    /// Organise into `YYYY/YYYY-MM-DD_{project}` (omitting `_{project}` when blank).
    ByDateAndProject,
    /// Custom folder path template using the same `{token}` syntax as [`RenameTemplate`],
    /// separated by `/`. Path-traversal components (`..`, root prefixes) are rejected.
    Custom(String),
}

impl FolderOrganization {
    /// Parse a CLI or config key into a [`FolderOrganization`].
    ///
    /// Built-in keys: `"flat"`, `"preserve"`, `"date-ymd"` (or `"date"`), `"date-ym"`,
    /// `"project"`, `"date-project"`. Anything prefixed with `"custom:"` parses the
    /// remainder as a custom template.
    pub fn parse(s: &str) -> Result<Self> {
        let trimmed = s.trim();
        if let Some(rest) = trimmed.strip_prefix("custom:") {
            if rest.trim().is_empty() {
                return Err(Error::InvalidArgument(
                    "custom folder organisation template cannot be empty".into(),
                ));
            }
            return Ok(FolderOrganization::Custom(rest.trim().to_string()));
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "flat" | "" => Ok(FolderOrganization::Flat),
            "preserve" | "preserve-relative" => Ok(FolderOrganization::PreserveRelative),
            "date" | "date-ymd" | "ymd" => Ok(FolderOrganization::ByDateYmd),
            "date-ym" | "ym" => Ok(FolderOrganization::ByDateYm),
            "project" => Ok(FolderOrganization::ByProject),
            "date-project" | "date-and-project" => Ok(FolderOrganization::ByDateAndProject),
            other => Err(Error::InvalidArgument(format!(
                "unknown folder organisation {other:?}; expected flat, preserve, date-ymd, \
                 date-ym, project, date-project, or custom:<template>"
            ))),
        }
    }

    /// Short human-readable label.
    pub fn label(&self) -> String {
        match self {
            FolderOrganization::Flat => "flat (destination root)".to_string(),
            FolderOrganization::PreserveRelative => "preserve source subfolders".to_string(),
            FolderOrganization::ByDateYmd => "by date (YYYY/YYYY-MM-DD)".to_string(),
            FolderOrganization::ByDateYm => "by date (YYYY/MM)".to_string(),
            FolderOrganization::ByProject => "by project".to_string(),
            FolderOrganization::ByDateAndProject => "by date and project".to_string(),
            FolderOrganization::Custom(t) => format!("custom ({t})"),
        }
    }
}

/// How to handle a destination filename that already exists or collides with another file
/// in the same batch.
///
/// There is deliberately no "overwrite" variant: spec §7 forbids silently overwriting
/// files during import or batch rename.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CollisionPolicy {
    /// Refuse to write the colliding file and report the collision clearly.
    #[default]
    Fail,
    /// Disambiguate safely by appending `_1`, `_2`, ... before the file extension.
    AutoSuffix,
}

impl CollisionPolicy {
    /// Parse a CLI or config key (`"fail"` / `"skip"` or `"suffix"` / `"auto-suffix"`).
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "fail" | "skip" | "error" => Ok(CollisionPolicy::Fail),
            "suffix" | "auto-suffix" | "rename" => Ok(CollisionPolicy::AutoSuffix),
            other => Err(Error::InvalidArgument(format!(
                "unknown collision policy {other:?}; expected fail or auto-suffix"
            ))),
        }
    }
}

/// User-supplied context values substituted into [`RenameTemplate`] and
/// [`FolderOrganization`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameContext {
    /// Free-form custom text (`{custom}`).
    pub custom_text: String,
    /// Client name (`{client}`).
    pub client: String,
    /// Project name (`{project}`).
    pub project: String,
    /// Session name (`{session}`).
    pub session: String,
    /// First sequence number (`{seq}`). Defaults to 1.
    pub sequence_start: u32,
    /// Minimum digit width for `{seq}` when no explicit `:N` width is given. Defaults to 4.
    pub sequence_padding: usize,
}

impl Default for RenameContext {
    fn default() -> Self {
        RenameContext {
            custom_text: String::new(),
            client: String::new(),
            project: String::new(),
            session: String::new(),
            sequence_start: 1,
            sequence_padding: 4,
        }
    }
}

/// Metadata about a single file passed to [`RenameTemplate`] evaluation.
#[derive(Clone, Debug)]
pub struct TemplateItem<'a> {
    /// Original file name (including extension), e.g. `"P1022703.RW2"`.
    pub file_name: &'a str,
    /// Capture timestamp in Unix seconds (UTC), if recorded in EXIF.
    pub captured_at_unix: Option<i64>,
    /// File modification time in Unix seconds (UTC), used if `captured_at_unix` is absent.
    pub file_mtime_unix: Option<i64>,
    /// Camera make.
    pub make: &'a str,
    /// Camera model.
    pub model: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TemplateSegment {
    Literal(String),
    Orig,
    Custom,
    Date,
    DateIso,
    Year,
    Month,
    Day,
    Time,
    Hour,
    Minute,
    Second,
    Client,
    Project,
    Session,
    Camera,
    Model,
    Make,
    Seq { padding: Option<usize> },
}

/// Validated filename or folder-path template using `{token}` placeholders.
///
/// Supported tokens:
/// `{orig}` / `{original}`, `{custom}`, `{date}` (`YYYYMMDD`), `{date_iso}` (`YYYY-MM-DD`),
/// `{year}` / `{YYYY}`, `{month}` / `{MM}`, `{day}` / `{DD}`, `{time}` (`HHMMSS`),
/// `{hour}` / `{HH}`, `{minute}` / `{mm}`, `{second}` / `{ss}`, `{client}`, `{project}`,
/// `{session}`, `{camera}`, `{make}`, `{seq}` (or `{seq:N}` for N digits).
/// Use `{{` and `}}` for literal braces. Extensions are always preserved automatically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameTemplate {
    raw: String,
    segments: Vec<TemplateSegment>,
}

impl RenameTemplate {
    /// Parse and validate a template string.
    pub fn parse(pattern: &str) -> Result<Self> {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            return Err(Error::InvalidArgument(
                "rename template cannot be empty".into(),
            ));
        }

        let mut segments = Vec::new();
        let mut literal = String::new();
        let mut chars = trimmed.chars().peekable();

        while let Some(ch) = chars.next() {
            match ch {
                '{' => {
                    if chars.peek() == Some(&'{') {
                        chars.next();
                        literal.push('{');
                        continue;
                    }
                    if !literal.is_empty() {
                        segments.push(TemplateSegment::Literal(std::mem::take(&mut literal)));
                    }
                    let mut token = String::new();
                    let mut closed = false;
                    for tc in chars.by_ref() {
                        if tc == '}' {
                            closed = true;
                            break;
                        }
                        if tc == '{' {
                            return Err(Error::InvalidArgument(
                                "nested '{' inside rename template token".into(),
                            ));
                        }
                        token.push(tc);
                    }
                    if !closed {
                        return Err(Error::InvalidArgument(format!(
                            "unclosed '{{' in rename template {pattern:?}"
                        )));
                    }
                    segments.push(parse_token(token.trim())?);
                }
                '}' => {
                    if chars.peek() == Some(&'}') {
                        chars.next();
                        literal.push('}');
                    } else {
                        return Err(Error::InvalidArgument(format!(
                            "unmatched '}}' in rename template {pattern:?}"
                        )));
                    }
                }
                other => literal.push(other),
            }
        }
        if !literal.is_empty() {
            segments.push(TemplateSegment::Literal(literal));
        }

        Ok(RenameTemplate {
            raw: trimmed.to_string(),
            segments,
        })
    }

    /// Original template source string.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Render the raw (unsanitised) string for an item.
    fn render_raw(&self, item: &TemplateItem<'_>, ctx: &RenameContext, seq_offset: u32) -> String {
        let (stem, _ext) = split_stem_and_ext(item.file_name);
        let ts = item.captured_at_unix.or(item.file_mtime_unix);
        let date_parts = ts.map(unix_to_utc_parts);
        let seq_num = ctx.sequence_start.saturating_add(seq_offset);
        let default_pad = ctx.sequence_padding.clamp(1, 10);

        let mut out = String::new();
        for seg in &self.segments {
            match seg {
                TemplateSegment::Literal(s) => out.push_str(s),
                TemplateSegment::Orig => out.push_str(stem),
                TemplateSegment::Custom => out.push_str(ctx.custom_text.trim()),
                TemplateSegment::Client => out.push_str(ctx.client.trim()),
                TemplateSegment::Project => out.push_str(ctx.project.trim()),
                TemplateSegment::Session => out.push_str(ctx.session.trim()),
                TemplateSegment::Camera => {
                    let make = item.make.trim();
                    let model = item.model.trim();
                    match (make.is_empty(), model.is_empty()) {
                        (false, false) => {
                            if model.to_lowercase().starts_with(&make.to_lowercase()) {
                                out.push_str(model);
                            } else {
                                out.push_str(make);
                                out.push(' ');
                                out.push_str(model);
                            }
                        }
                        (false, true) => out.push_str(make),
                        (true, false) => out.push_str(model),
                        (true, true) => out.push_str("unknown-camera"),
                    }
                }
                TemplateSegment::Model => {
                    let model = item.model.trim();
                    if !model.is_empty() {
                        out.push_str(model);
                    } else {
                        out.push_str("unknown-model");
                    }
                }
                TemplateSegment::Make => {
                    let make = if !item.make.trim().is_empty() {
                        item.make.trim()
                    } else {
                        "unknown-make"
                    };
                    out.push_str(make);
                }
                TemplateSegment::Date => match date_parts {
                    Some((y, m, d, _, _, _)) => out.push_str(&format!("{y:04}{m:02}{d:02}")),
                    None => out.push_str("undated"),
                },
                TemplateSegment::DateIso => match date_parts {
                    Some((y, m, d, _, _, _)) => out.push_str(&format!("{y:04}-{m:02}-{d:02}")),
                    None => out.push_str("undated"),
                },
                TemplateSegment::Year => match date_parts {
                    Some((y, _, _, _, _, _)) => out.push_str(&format!("{y:04}")),
                    None => out.push_str("undated"),
                },
                TemplateSegment::Month => match date_parts {
                    Some((_, m, _, _, _, _)) => out.push_str(&format!("{m:02}")),
                    None => out.push_str("00"),
                },
                TemplateSegment::Day => match date_parts {
                    Some((_, _, d, _, _, _)) => out.push_str(&format!("{d:02}")),
                    None => out.push_str("00"),
                },
                TemplateSegment::Time => match date_parts {
                    Some((_, _, _, h, min, s)) => out.push_str(&format!("{h:02}{min:02}{s:02}")),
                    None => out.push_str("000000"),
                },
                TemplateSegment::Hour => match date_parts {
                    Some((_, _, _, h, _, _)) => out.push_str(&format!("{h:02}")),
                    None => out.push_str("00"),
                },
                TemplateSegment::Minute => match date_parts {
                    Some((_, _, _, _, min, _)) => out.push_str(&format!("{min:02}")),
                    None => out.push_str("00"),
                },
                TemplateSegment::Second => match date_parts {
                    Some((_, _, _, _, _, s)) => out.push_str(&format!("{s:02}")),
                    None => out.push_str("00"),
                },
                TemplateSegment::Seq { padding } => {
                    let width = padding.unwrap_or(default_pad).clamp(1, 10);
                    out.push_str(&format!("{seq_num:0width$}"));
                }
            }
        }
        out
    }

    /// Render a filesystem-safe filename stem (without extension).
    pub fn render_stem(
        &self,
        item: &TemplateItem<'_>,
        ctx: &RenameContext,
        seq_offset: u32,
    ) -> String {
        let raw = self.render_raw(item, ctx, seq_offset);
        let clean = sanitize_component(&raw);
        if clean.is_empty() {
            let (orig_stem, _) = split_stem_and_ext(item.file_name);
            let fallback = sanitize_component(orig_stem);
            if fallback.is_empty() {
                "photo".to_string()
            } else {
                fallback
            }
        } else {
            clean
        }
    }

    /// Render a complete filename, always preserving the original file's extension.
    pub fn render_filename(
        &self,
        item: &TemplateItem<'_>,
        ctx: &RenameContext,
        seq_offset: u32,
    ) -> String {
        let (_, ext) = split_stem_and_ext(item.file_name);
        let stem = self.render_stem(item, ctx, seq_offset);
        if ext.is_empty() {
            stem
        } else {
            format!("{stem}.{ext}")
        }
    }

    /// Render a safe relative directory path for [`FolderOrganization::Custom`].
    ///
    /// Rejects path-traversal components (`..`, absolute roots) so destination files can
    /// never escape the destination root.
    pub fn render_relative_dir(
        &self,
        item: &TemplateItem<'_>,
        ctx: &RenameContext,
        seq_offset: u32,
    ) -> Result<PathBuf> {
        let raw = self.render_raw(item, ctx, seq_offset);
        if raw.starts_with('/') || raw.starts_with('\\') {
            return Err(Error::InvalidArgument(format!(
                "custom folder template produced an absolute path {raw:?}"
            )));
        }
        let mut rel = PathBuf::new();
        for part in raw.split(['/', '\\']) {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed == "." || trimmed == ".." {
                return Err(Error::InvalidArgument(format!(
                    "custom folder template produced unsafe path component {trimmed:?}"
                )));
            }
            let clean = sanitize_component(trimmed);
            if !clean.is_empty() {
                rel.push(clean);
            }
        }
        Ok(rel)
    }
}

fn parse_token(tok: &str) -> Result<TemplateSegment> {
    if tok.is_empty() {
        return Err(Error::InvalidArgument(
            "empty '{}' token in rename template".into(),
        ));
    }
    if let Some(rest) = tok.strip_prefix("seq:") {
        let width: usize = rest.parse().map_err(|_| {
            Error::InvalidArgument(format!(
                "invalid sequence width in '{{seq:{rest}}}'; expected 1..=10"
            ))
        })?;
        if !(1..=10).contains(&width) {
            return Err(Error::InvalidArgument(format!(
                "sequence width {width} out of range (expected 1..=10)"
            )));
        }
        return Ok(TemplateSegment::Seq {
            padding: Some(width),
        });
    }
    match tok {
        "orig" | "original" => Ok(TemplateSegment::Orig),
        "custom" => Ok(TemplateSegment::Custom),
        "date" => Ok(TemplateSegment::Date),
        "date_iso" => Ok(TemplateSegment::DateIso),
        "year" | "YYYY" => Ok(TemplateSegment::Year),
        "month" | "MM" => Ok(TemplateSegment::Month),
        "day" | "DD" => Ok(TemplateSegment::Day),
        "time" => Ok(TemplateSegment::Time),
        "hour" | "HH" => Ok(TemplateSegment::Hour),
        "minute" | "mm" => Ok(TemplateSegment::Minute),
        "second" | "ss" => Ok(TemplateSegment::Second),
        "client" => Ok(TemplateSegment::Client),
        "project" => Ok(TemplateSegment::Project),
        "session" => Ok(TemplateSegment::Session),
        "camera" => Ok(TemplateSegment::Camera),
        "model" => Ok(TemplateSegment::Model),
        "make" => Ok(TemplateSegment::Make),
        "seq" => Ok(TemplateSegment::Seq { padding: None }),
        other => Err(Error::InvalidArgument(format!(
            "unknown rename template token '{{{other}}}'; supported tokens: \
             {{orig}}, {{custom}}, {{date}}, {{date_iso}}, {{year}}, {{month}}, {{day}}, \
             {{time}}, {{hour}}, {{minute}}, {{second}}, {{client}}, {{project}}, \
             {{session}}, {{camera}}, {{model}}, {{make}}, {{seq}}, {{seq:N}}"
        ))),
    }
}

/// Sanitize a single filename or folder component so it cannot contain path separators,
/// control characters, or platform-reserved characters.
fn sanitize_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let bad = matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            || ch.is_control();
        if bad {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim_matches(|c: char| c.is_whitespace() || c == '.');
    // Collapse runs of whitespace/underscores gently only if they resulted from empty tokens
    // would be surprising; preserve literal punctuation while forbidding "." / "..".
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        String::new()
    } else {
        trimmed.to_string()
    }
}

/// Split a filename into `(stem, extension_without_dot)`.
pub(crate) fn split_stem_and_ext(file_name: &str) -> (&str, &str) {
    match file_name.rfind('.') {
        Some(idx) if idx > 0 && idx + 1 < file_name.len() => {
            (&file_name[..idx], &file_name[idx + 1..])
        }
        _ => (file_name, ""),
    }
}

/// Convert Unix seconds (UTC) into `(year, month, day, hour, minute, second)`.
pub(crate) fn unix_to_utc_parts(unix_secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = unix_secs.div_euclid(86_400);
    let secs = unix_secs.rem_euclid(86_400) as u32;
    let (y, m, d) = civil_from_days(days);
    (y, m, d, secs / 3600, (secs % 3600) / 60, secs % 60)
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to `(year, month, day)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

// ---------------------------------------------------------------------------
// Sidecar discovery & path mapping
// ---------------------------------------------------------------------------

/// How a sidecar file is named relative to its RAW file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidecarStyle {
    /// `<raw_stem>.<ext>`, e.g. `IMG_0001.xmp`.
    Stem,
    /// `<raw_filename>.<ext>`, e.g. `IMG_0001.RW2.xmp`.
    FullName,
}

/// A sidecar file associated with a RAW photograph on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidecarFile {
    /// Absolute path of the sidecar on disk.
    pub path: PathBuf,
    /// Original extension without leading dot, preserving case (e.g. `"xmp"` or `"XMP"`).
    pub extension: String,
    /// Whether the sidecar was named `<stem>.<ext>` or `<stem>.<raw_ext>.<ext>`.
    pub style: SidecarStyle,
}

impl SidecarFile {
    /// Compute the matching sidecar path for a renamed/relocated RAW at `dest_raw`.
    pub fn target_path_for(&self, dest_raw: &Path) -> PathBuf {
        let parent = dest_raw.parent().unwrap_or_else(|| Path::new(""));
        let raw_name = dest_raw
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (stem, _) = split_stem_and_ext(&raw_name);
        let name = match self.style {
            SidecarStyle::Stem => format!("{stem}.{}", self.extension),
            SidecarStyle::FullName => format!("{raw_name}.{}", self.extension),
        };
        parent.join(name)
    }
}

/// Find regular sidecar files in the same directory as `raw_path`.
///
/// Matches `<stem>.<sidecar_ext>` and `<filename>.<sidecar_ext>` (case-insensitive on
/// the base prefix and extension so APFS/HFS+ and camera conventions work naturally),
/// ignoring symlinks and subdirectories.
pub fn find_sidecars(raw_path: &Path) -> Vec<SidecarFile> {
    let Some(parent) = raw_path.parent() else {
        return Vec::new();
    };
    let Some(raw_name_os) = raw_path.file_name() else {
        return Vec::new();
    };
    let raw_name = raw_name_os.to_string_lossy();
    let (raw_stem, _) = split_stem_and_ext(&raw_name);
    let raw_name_lower = raw_name.to_ascii_lowercase();
    let raw_stem_lower = raw_stem.to_ascii_lowercase();

    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.eq_ignore_ascii_case(&raw_name) {
            continue;
        }
        let (cand_base, cand_ext) = split_stem_and_ext(&name);
        if cand_ext.is_empty() {
            continue;
        }
        let ext_lower = cand_ext.to_ascii_lowercase();
        if !KNOWN_SIDECAR_EXTENSIONS.contains(&ext_lower.as_str()) {
            continue;
        }
        let base_lower = cand_base.to_ascii_lowercase();
        if base_lower == raw_stem_lower {
            found.push(SidecarFile {
                path: entry.path(),
                extension: cand_ext.to_string(),
                style: SidecarStyle::Stem,
            });
        } else if base_lower == raw_name_lower {
            found.push(SidecarFile {
                path: entry.path(),
                extension: cand_ext.to_string(),
                style: SidecarStyle::FullName,
            });
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// Check whether `path` has a known sidecar extension.
pub fn looks_like_sidecar(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    KNOWN_SIDECAR_EXTENSIONS.contains(&lower.as_str())
}

// ---------------------------------------------------------------------------
// Import scan, live preview & planning
// ---------------------------------------------------------------------------

/// A collision recorded during import when a destination file already exists or two
/// source files map to the same destination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportCollision {
    /// The source file that was not transferred.
    pub source_path: PathBuf,
    /// The conflicting destination path.
    pub destination_path: PathBuf,
    /// Human-readable explanation.
    pub reason: String,
}

/// One candidate RAW file discovered during [`Library::scan_import_folder`].
#[derive(Clone, Debug)]
pub struct ImportCandidate {
    /// Original path on disk.
    pub source_path: PathBuf,
    /// Subdirectory path relative to the scanned root folder.
    pub relative_dir: PathBuf,
    /// Header metadata from the RAW decoder.
    pub metadata: SourceMetadata,
    /// Additional decoder facts.
    pub file_info: RawFileInfo,
    /// File size in bytes.
    pub file_size: u64,
    /// Modification time in Unix seconds (UTC), if reported.
    pub file_mtime_unix: Option<i64>,
    /// BLAKE3 content hash, populated when scanning with `compute_hashes = true`.
    pub content_hash: Option<ContentHash>,
    /// Sidecar files associated with this RAW.
    pub sidecars: Vec<SidecarFile>,
}

/// Cached scan of a source folder, enabling instant live preview as the user changes
/// import mode, destination, folder organisation, or rename template.
#[derive(Clone, Debug)]
pub struct ImportScan {
    /// Root folder that was scanned.
    pub source_dir: PathBuf,
    /// Total regular files encountered during the walk.
    pub visited: usize,
    /// Files skipped because their extension is not a known RAW type.
    pub skipped_not_raw: usize,
    /// Valid RAW candidates ready to be planned.
    pub candidates: Vec<ImportCandidate>,
    /// Files that failed header identification during the scan.
    pub scan_failures: Vec<ImportFailure>,
}

/// Planned action for one item in an [`ImportPlan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlannedImportAction {
    /// File will be imported (added in place, copied, moved, or placed in managed storage).
    Import,
    /// Exact path is already catalogued.
    DuplicatePath {
        /// Existing photo id in the catalog.
        existing_photo_id: PhotoId,
    },
    /// Identical content is already catalogued or appears earlier in this same batch.
    DuplicateContent {
        /// Existing photo id if already in the catalog (`None` if duplicate within this batch).
        existing_photo_id: Option<PhotoId>,
        /// Path of the existing/earlier file.
        existing_path: PathBuf,
    },
    /// Destination path (or sidecar) collides and [`CollisionPolicy::Fail`] is active.
    Collision {
        /// Why the destination collided.
        reason: String,
    },
    /// Source file failed identification or cannot be imported.
    Failure {
        /// Why it failed.
        reason: String,
    },
}

/// One entry in an [`ImportPlan`].
#[derive(Clone, Debug)]
pub struct PlannedImportItem {
    /// Source RAW path.
    pub source_path: PathBuf,
    /// Resolved destination RAW path (equals `source_path` for `AddInPlace`).
    pub destination_path: PathBuf,
    /// Planned `(source_sidecar, destination_sidecar)` pairs.
    pub sidecars: Vec<(PathBuf, PathBuf)>,
    /// What import will do with this file.
    pub action: PlannedImportAction,
    /// True when the destination filename differs from the source filename.
    pub renamed: bool,
    /// True when `_1`, `_2`, ... had to be appended under [`CollisionPolicy::AutoSuffix`].
    pub auto_suffixed: bool,
}

/// Dry-run / live preview of an import run.
#[derive(Clone, Debug)]
pub struct ImportPlan {
    /// Mode being previewed.
    pub mode: ImportMode,
    /// Destination root folder (`None` for `AddInPlace`).
    pub destination_root: Option<PathBuf>,
    /// Total regular files found.
    pub visited: usize,
    /// Files skipped as non-RAW.
    pub skipped_not_raw: usize,
    /// Per-file planned outcomes, in deterministic order.
    pub items: Vec<PlannedImportItem>,
    /// Number of files ready to import.
    pub ready_count: usize,
    /// Number of duplicate files that will be skipped.
    pub duplicate_count: usize,
    /// Number of collisions that block transfer.
    pub collision_count: usize,
    /// Number of files that failed header identification.
    pub failure_count: usize,
    /// Total associated sidecar files that will be transferred.
    pub sidecar_count: usize,
    /// True when `mode == Move` and `allow_delete_source` has not been set yet.
    pub requires_move_consent: bool,
}

impl ImportPlan {
    /// Human-readable one-line summary for CLI and UI status bars.
    pub fn summary(&self) -> String {
        let mut s = format!(
            "{}: {} ready, {} duplicate(s), {} collision(s), {} failed, {} skipped as non-RAW",
            self.mode.label(),
            self.ready_count,
            self.duplicate_count,
            self.collision_count,
            self.failure_count,
            self.skipped_not_raw,
        );
        if self.sidecar_count > 0 {
            s.push_str(&format!(", {} sidecar(s)", self.sidecar_count));
        }
        if self.requires_move_consent {
            s.push_str(" [move requires explicit consent]");
        }
        s
    }
}

/// Validate import options and return the resolved destination root (for non-AddInPlace
/// modes) and parsed rename/folder templates.
pub(crate) struct ValidatedImportConfig {
    pub destination_root: Option<PathBuf>,
    pub rename_template: Option<RenameTemplate>,
    pub custom_folder_template: Option<RenameTemplate>,
}

pub(crate) fn validate_import_options(
    options: &ImportOptions,
    require_move_consent: bool,
) -> Result<ValidatedImportConfig> {
    let rename_template = match &options.rename_template {
        Some(pat) if !pat.trim().is_empty() => {
            if options.mode == ImportMode::AddInPlace {
                return Err(Error::InvalidArgument(
                    "rename templates cannot be used with Add in Place (originals are never \
                     modified); choose Copy, Move, or Managed, or batch-rename after import"
                        .into(),
                ));
            }
            Some(RenameTemplate::parse(pat)?)
        }
        _ => None,
    };

    let custom_folder_template = match &options.folder_organization {
        FolderOrganization::Custom(pat) => Some(RenameTemplate::parse(pat)?),
        _ => None,
    };

    let destination_root = match options.mode {
        ImportMode::AddInPlace => None,
        ImportMode::Copy | ImportMode::Move => {
            let Some(dest) = &options.destination else {
                return Err(Error::InvalidArgument(format!(
                    "{} import requires a destination folder",
                    options.mode.label()
                )));
            };
            if dest.as_os_str().is_empty() {
                return Err(Error::InvalidArgument(
                    "destination folder path cannot be empty".into(),
                ));
            }
            if options.mode == ImportMode::Move
                && require_move_consent
                && !options.allow_delete_source
            {
                return Err(Error::InvalidArgument(
                    "move import deletes originals after verified copy and requires explicit \
                     consent (allow_delete_source = true)"
                        .into(),
                ));
            }
            Some(dest.clone())
        }
        ImportMode::Managed => Some(
            options
                .destination
                .clone()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(default_managed_originals_dir),
        ),
    };

    Ok(ValidatedImportConfig {
        destination_root,
        rename_template,
        custom_folder_template,
    })
}

/// Resolve the relative subfolder under the destination root for one candidate.
fn resolve_subfolder(
    org: &FolderOrganization,
    custom_tpl: Option<&RenameTemplate>,
    candidate: &ImportCandidate,
    item: &TemplateItem<'_>,
    ctx: &RenameContext,
    seq_offset: u32,
) -> Result<PathBuf> {
    let ts = item.captured_at_unix.or(item.file_mtime_unix);
    match org {
        FolderOrganization::Flat => Ok(PathBuf::new()),
        FolderOrganization::PreserveRelative => Ok(sanitize_relative_dir(&candidate.relative_dir)),
        FolderOrganization::ByDateYmd => match ts.map(unix_to_utc_parts) {
            Some((y, m, d, _, _, _)) => {
                Ok(PathBuf::from(format!("{y:04}")).join(format!("{y:04}-{m:02}-{d:02}")))
            }
            None => Ok(PathBuf::from("undated")),
        },
        FolderOrganization::ByDateYm => match ts.map(unix_to_utc_parts) {
            Some((y, m, _, _, _, _)) => {
                Ok(PathBuf::from(format!("{y:04}")).join(format!("{m:02}")))
            }
            None => Ok(PathBuf::from("undated")),
        },
        FolderOrganization::ByProject => {
            let proj = sanitize_component(&ctx.project);
            let dir = if proj.is_empty() {
                "unsorted".to_string()
            } else {
                proj
            };
            Ok(PathBuf::from(dir))
        }
        FolderOrganization::ByDateAndProject => {
            let proj = sanitize_component(&ctx.project);
            match ts.map(unix_to_utc_parts) {
                Some((y, m, d, _, _, _)) => {
                    let leaf = if proj.is_empty() {
                        format!("{y:04}-{m:02}-{d:02}")
                    } else {
                        format!("{y:04}-{m:02}-{d:02}_{proj}")
                    };
                    Ok(PathBuf::from(format!("{y:04}")).join(leaf))
                }
                None => {
                    if proj.is_empty() {
                        Ok(PathBuf::from("undated"))
                    } else {
                        Ok(PathBuf::from("undated").join(proj))
                    }
                }
            }
        }
        FolderOrganization::Custom(_) => {
            let tpl = custom_tpl.expect("validated custom folder template");
            tpl.render_relative_dir(item, ctx, seq_offset)
        }
    }
}

fn sanitize_relative_dir(rel: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in rel.components() {
        if let Component::Normal(os) = comp {
            let clean = sanitize_component(&os.to_string_lossy());
            if !clean.is_empty() {
                out.push(clean);
            }
        }
    }
    out
}

/// Normalise a path string for collision detection.
///
/// On macOS (case-insensitive APFS by default) and Windows, two paths differing only in
/// ASCII case refer to the same file, so we lowercase the key to catch collisions before
/// touching disk.
pub(crate) fn collision_key(path: &Path) -> String {
    let s = path.to_string_lossy();
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        s.to_lowercase()
    } else {
        s.into_owned()
    }
}

/// Return true if two paths point to the exact same file location (even if one is not yet
/// canonicalised or differs only in case on a case-insensitive filesystem).
fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if collision_key(a) == collision_key(b) {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return collision_key(&ca) == collision_key(&cb);
    }
    if let (Some(pa), Some(na), Some(pb), Some(nb)) =
        (a.parent(), a.file_name(), b.parent(), b.file_name())
    {
        if let (Ok(cpa), Ok(cpb)) = (fs::canonicalize(pa), fs::canonicalize(pb)) {
            return collision_key(&cpa.join(na)) == collision_key(&cpb.join(nb));
        }
    }
    false
}

/// Resolve a destination path and its sidecar paths, checking against disk, catalog, and
/// already-claimed targets in the current batch.
///
/// Returns `Ok((dest_raw, sidecar_pairs, auto_suffixed))` or `Err(reason)` if a collision
/// occurs under [`CollisionPolicy::Fail`].
#[allow(clippy::too_many_arguments)]
fn resolve_collision_free_destination(
    source_raw: &Path,
    dest_dir: &Path,
    base_filename: &str,
    sidecars: &[SidecarFile],
    policy: CollisionPolicy,
    claimed_paths: &HashSet<String>,
    vacating_paths: &HashSet<String>,
    catalog_has_path: &dyn Fn(&Path) -> Result<bool>,
) -> Result<std::result::Result<(PathBuf, Vec<(PathBuf, PathBuf)>, bool), String>> {
    let (stem, ext) = split_stem_and_ext(base_filename);

    let check_candidate = |cand_raw: &Path| -> Result<Option<String>> {
        let raw_key = collision_key(cand_raw);
        if claimed_paths.contains(&raw_key) {
            return Ok(Some(format!(
                "another file in this batch already targets {}",
                cand_raw.display()
            )));
        }
        if !vacating_paths.contains(&raw_key) {
            if paths_refer_to_same_file(source_raw, cand_raw) && vacating_paths.is_empty() {
                return Ok(Some(format!(
                    "destination {} is the same file as the source",
                    cand_raw.display()
                )));
            }
            if cand_raw.exists() {
                return Ok(Some(format!(
                    "destination {} already exists on disk",
                    cand_raw.display()
                )));
            }
            if catalog_has_path(cand_raw)? {
                return Ok(Some(format!(
                    "destination {} is already catalogued",
                    cand_raw.display()
                )));
            }
        }
        for sc in sidecars {
            let sc_dest = sc.target_path_for(cand_raw);
            let sc_key = collision_key(&sc_dest);
            if claimed_paths.contains(&sc_key) {
                return Ok(Some(format!(
                    "sidecar destination {} collides with another file in this batch",
                    sc_dest.display()
                )));
            }
            if !vacating_paths.contains(&sc_key) && sc_dest.exists() {
                return Ok(Some(format!(
                    "sidecar destination {} already exists on disk",
                    sc_dest.display()
                )));
            }
        }
        Ok(None)
    };

    let initial = dest_dir.join(base_filename);
    match check_candidate(&initial)? {
        None => {
            let sc_pairs = sidecars
                .iter()
                .map(|sc| (sc.path.clone(), sc.target_path_for(&initial)))
                .collect();
            return Ok(Ok((initial, sc_pairs, false)));
        }
        Some(reason) => {
            if policy == CollisionPolicy::Fail {
                return Ok(Err(reason));
            }
        }
    }

    // CollisionPolicy::AutoSuffix: try _1, _2, ... up to a generous bound.
    for n in 1u32..=99_999 {
        let suffixed_name = if ext.is_empty() {
            format!("{stem}_{n}")
        } else {
            format!("{stem}_{n}.{ext}")
        };
        let candidate = dest_dir.join(suffixed_name);
        if check_candidate(&candidate)?.is_none() {
            let sc_pairs = sidecars
                .iter()
                .map(|sc| (sc.path.clone(), sc.target_path_for(&candidate)))
                .collect();
            return Ok(Ok((candidate, sc_pairs, true)));
        }
    }

    Ok(Err(format!(
        "could not find an unused filename for {base_filename} in {}",
        dest_dir.display()
    )))
}

// ---------------------------------------------------------------------------
// Verified file copy & atomic no-clobber placement
// ---------------------------------------------------------------------------

/// Copy `src` to `dest` via a sibling temporary file, verifying the destination file's
/// bytes on disk against `expected_hash` before atomically placing it at `dest`.
///
/// Guarantees:
/// - `dest` is never silently overwritten (`create_new` + no-clobber link/rename).
/// - If verification fails or any I/O error occurs, the temporary file is removed and
///   neither `src` nor any existing file at `dest` is modified.
pub(crate) fn verified_copy_file(
    src: &Path,
    dest: &Path,
    expected_hash: &ContentHash,
    expected_size: u64,
) -> Result<()> {
    if paths_refer_to_same_file(src, dest) {
        return Err(Error::InvalidArgument(format!(
            "refusing to copy {} onto itself",
            src.display()
        )));
    }
    if dest.exists() {
        return Err(Error::Io {
            path: dest.to_path_buf(),
            detail: "destination already exists; refusing to overwrite".into(),
        });
    }
    let parent = dest.parent().ok_or_else(|| {
        Error::InvalidArgument(format!("destination {} has no parent directory", dest.display()))
    })?;
    fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;

    let tmp = unique_temp_path(parent, dest)?;
    let write_res = stream_copy_to_new_file(src, &tmp, expected_size);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }

    // Re-read the written destination bytes from disk to verify integrity on the target
    // storage medium (local drive, USB card reader, or NAS).
    let actual_meta = match fs::metadata(&tmp) {
        Ok(m) => m,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            return Err(Error::io(&tmp, e));
        }
    };
    if actual_meta.len() != expected_size {
        let _ = fs::remove_file(&tmp);
        return Err(Error::Io {
            path: dest.to_path_buf(),
            detail: format!(
                "verified copy size mismatch: expected {expected_size} bytes, destination has {} bytes",
                actual_meta.len()
            ),
        });
    }
    let actual_hash = match hash_file(&tmp) {
        Ok(h) => h,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if actual_hash != *expected_hash {
        let _ = fs::remove_file(&tmp);
        return Err(Error::Io {
            path: dest.to_path_buf(),
            detail: format!(
                "verified copy checksum mismatch: source {}, destination {}",
                expected_hash.as_hex(),
                actual_hash.as_hex()
            ),
        });
    }

    if let Err(e) = place_without_overwrite(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn unique_temp_path(dir: &Path, target: &Path) -> Result<PathBuf> {
    let base = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let pid = std::process::id();
    for _ in 0..1000 {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let cand = dir.join(format!(".latent-tmp-{pid}-{n}-{base}"));
        if !cand.exists() {
            return Ok(cand);
        }
    }
    Err(Error::io(dir, "could not allocate a temporary filename"))
}

fn stream_copy_to_new_file(src: &Path, tmp: &Path, expected_size: u64) -> Result<()> {
    let mut reader = fs::File::open(src).map_err(|e| Error::io(src, e))?;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)
        .map_err(|e| Error::io(tmp, e))?;

    let mut buf = vec![0u8; COPY_BUF_BYTES];
    let mut total: u64 = 0;
    loop {
        let n = reader.read(&mut buf).map_err(|e| Error::io(src, e))?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| Error::io(tmp, e))?;
        total += n as u64;
    }
    writer.flush().map_err(|e| Error::io(tmp, e))?;
    writer.sync_all().map_err(|e| Error::io(tmp, e))?;
    if total != expected_size {
        return Err(Error::Io {
            path: tmp.to_path_buf(),
            detail: format!(
                "source file changed during copy: expected {expected_size} bytes, copied {total}"
            ),
        });
    }
    Ok(())
}

/// Move `tmp` to `dest` without overwriting an existing file at `dest`.
///
/// Prefers `fs::hard_link` + `remove_file(tmp)` because `hard_link` atomically fails with
/// `AlreadyExists` if `dest` appears concurrently. Falls back to an existence check +
/// `fs::rename` on filesystems that do not support hard links (e.g. exFAT / some SMB NAS).
fn place_without_overwrite(tmp: &Path, dest: &Path) -> Result<()> {
    match fs::hard_link(tmp, dest) {
        Ok(()) => {
            let _ = fs::remove_file(tmp);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(Error::Io {
            path: dest.to_path_buf(),
            detail: "destination already exists; refusing to overwrite".into(),
        }),
        Err(_) => {
            // Filesystem may not support hard links (exFAT, FAT32, SMB share).
            if dest.exists() {
                return Err(Error::Io {
                    path: dest.to_path_buf(),
                    detail: "destination already exists; refusing to overwrite".into(),
                });
            }
            fs::rename(tmp, dest).map_err(|e| Error::io(dest, e))
        }
    }
}

// ---------------------------------------------------------------------------
// Batch Rename types
// ---------------------------------------------------------------------------

/// Request for batch renaming catalogued photos after import.
#[derive(Clone, Debug)]
pub struct BatchRenameRequest {
    /// Filename template using `{token}` placeholders (extension is preserved automatically).
    pub template: String,
    /// Values for `{custom}`, `{client}`, `{project}`, `{session}`, and `{seq}`.
    pub context: RenameContext,
    /// Collision handling (`Fail` or `AutoSuffix`; never overwrites).
    pub collision_policy: CollisionPolicy,
}

/// Planned action for one photo in a [`BatchRenamePlan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlannedRenameAction {
    /// Will rename the photo (and its sidecars) to `new_path`.
    Rename,
    /// Target name matches the current name; nothing to do.
    Unchanged,
    /// Source file is missing/offline on disk.
    Missing,
    /// Destination collides and cannot be renamed safely.
    Collision {
        /// Why it collided.
        reason: String,
    },
}

/// One entry in a [`BatchRenamePlan`].
#[derive(Clone, Debug)]
pub struct PlannedRenameItem {
    /// Stable catalog photo id (unchanged by rename).
    pub photo_id: PhotoId,
    /// Current path on disk.
    pub old_path: PathBuf,
    /// Target path on disk (in the same directory as `old_path`).
    pub new_path: PathBuf,
    /// Planned `(old_sidecar, new_sidecar)` pairs.
    pub sidecars: Vec<(PathBuf, PathBuf)>,
    /// What batch rename will do.
    pub action: PlannedRenameAction,
    /// True when `_1`, `_2`, ... had to be appended under [`CollisionPolicy::AutoSuffix`].
    pub auto_suffixed: bool,
}

/// Dry-run / live preview of a batch rename.
#[derive(Clone, Debug)]
pub struct BatchRenamePlan {
    /// Planned items in input order.
    pub items: Vec<PlannedRenameItem>,
    /// Photos that will actually be renamed.
    pub rename_count: usize,
    /// Photos whose resolved name is identical to their current name.
    pub unchanged_count: usize,
    /// Photos missing from disk.
    pub missing_count: usize,
    /// Photos blocked by a collision.
    pub collision_count: usize,
    /// Total associated sidecars that will be renamed alongside their RAWs.
    pub sidecar_count: usize,
}

impl BatchRenamePlan {
    /// Human-readable one-line summary.
    pub fn summary(&self) -> String {
        format!(
            "{} to rename, {} unchanged, {} collision(s), {} missing, {} sidecar(s)",
            self.rename_count,
            self.unchanged_count,
            self.collision_count,
            self.missing_count,
            self.sidecar_count,
        )
    }
}

/// Outcome of one successfully renamed photo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenamedPhoto {
    /// Stable catalog photo id.
    pub photo_id: PhotoId,
    /// Previous path.
    pub old_path: PathBuf,
    /// New path.
    pub new_path: PathBuf,
    /// Number of associated sidecars renamed alongside this photo.
    pub sidecars_renamed: usize,
}

/// Result of [`Library::batch_rename`].
#[derive(Clone, Debug, Default)]
pub struct BatchRenameReport {
    /// Photos successfully renamed on disk and updated in the catalog.
    pub renamed: Vec<RenamedPhoto>,
    /// Photos skipped because the new name matched the existing name.
    pub unchanged: usize,
    /// Total sidecar files renamed.
    pub sidecars_renamed: usize,
    /// Any photos that could not be renamed (missing, collision, or I/O error).
    pub failures: Vec<ImportFailure>,
}

impl BatchRenameReport {
    /// Human-readable one-line summary.
    pub fn summary(&self) -> String {
        format!(
            "renamed {} photo(s) ({} sidecar(s)), {} unchanged, {} failed",
            self.renamed.len(),
            self.sidecars_renamed,
            self.unchanged,
            self.failures.len()
        )
    }
}

// ---------------------------------------------------------------------------
// Library methods for scanning, live previewing, transferring & batch renaming
// ---------------------------------------------------------------------------

impl Library {
    /// Scan a folder once to gather RAW candidates, metadata, sidecars, and (optionally)
    /// BLAKE3 content hashes.
    ///
    /// Pass the returned [`ImportScan`] to [`Library::plan_import_from_scan`] on every UI
    /// edit for instant live previews without re-reading disk.
    pub fn scan_import_folder(
        &self,
        dir: &Path,
        options: &ImportOptions,
        compute_hashes: bool,
    ) -> Result<ImportScan> {
        if !dir.is_dir() {
            return Err(Error::io(dir, "not a directory"));
        }
        let mut files = Vec::new();
        crate::collect_files(dir, options, &mut files)?;
        files.sort();

        let mut scan = ImportScan {
            source_dir: dir.to_path_buf(),
            visited: files.len(),
            skipped_not_raw: 0,
            candidates: Vec::new(),
            scan_failures: Vec::new(),
        };

        for path in files {
            if !options.attempt_unknown_extensions && !looks_like_raw(&path) {
                scan.skipped_not_raw += 1;
                continue;
            }
            let (metadata, file_info) = match identify(&path) {
                Ok(v) => v,
                Err(e) => {
                    if e.is_per_file() {
                        scan.scan_failures.push(ImportFailure {
                            path,
                            reason: e.to_string(),
                        });
                        continue;
                    }
                    return Err(e);
                }
            };
            let fs_meta = fs::metadata(&path).map_err(|e| Error::io(&path, e))?;
            let file_size = fs_meta.len();
            let file_mtime_unix = fs_meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            let content_hash = if compute_hashes {
                Some(hash_file(&path)?)
            } else {
                None
            };
            let relative_dir = path
                .parent()
                .and_then(|p| p.strip_prefix(dir).ok())
                .map(Path::to_path_buf)
                .unwrap_or_default();
            let sidecars = find_sidecars(&path);

            scan.candidates.push(ImportCandidate {
                source_path: path,
                relative_dir,
                metadata,
                file_info,
                file_size,
                file_mtime_unix,
                content_hash,
                sidecars,
            });
        }

        Ok(scan)
    }

    /// Build a live preview [`ImportPlan`] from a previously cached [`ImportScan`].
    ///
    /// Does not modify disk or the catalog. Validates templates, checks duplicates by path
    /// and (when hashed) by content hash, resolves destination paths and sidecars, and
    /// flags any collisions.
    pub fn plan_import_from_scan(
        &self,
        scan: &ImportScan,
        options: &ImportOptions,
    ) -> Result<ImportPlan> {
        let cfg = validate_import_options(options, /*require_move_consent=*/ false)?;
        let mut plan = ImportPlan {
            mode: options.mode,
            destination_root: cfg.destination_root.clone(),
            visited: scan.visited,
            skipped_not_raw: scan.skipped_not_raw,
            items: Vec::with_capacity(scan.candidates.len() + scan.scan_failures.len()),
            ready_count: 0,
            duplicate_count: 0,
            collision_count: 0,
            failure_count: scan.scan_failures.len(),
            sidecar_count: 0,
            requires_move_consent: options.mode == ImportMode::Move && !options.allow_delete_source,
        };

        let mut claimed_paths: HashSet<String> = HashSet::new();
        let mut batch_hashes: HashMap<String, PathBuf> = HashMap::new();
        let mut seq_offset: u32 = 0;

        for cand in &scan.candidates {
            // 1. Pre-transfer duplicate checks (source path, catalog content hash, in-batch hash).
            if let Some(existing) = self.catalog().photo_by_path(&cand.source_path)? {
                plan.duplicate_count += 1;
                plan.items.push(PlannedImportItem {
                    source_path: cand.source_path.clone(),
                    destination_path: cand.source_path.clone(),
                    sidecars: Vec::new(),
                    action: PlannedImportAction::DuplicatePath {
                        existing_photo_id: existing.photo_id,
                    },
                    renamed: false,
                    auto_suffixed: false,
                });
                continue;
            }
            if let Some(hash) = cand.content_hash.as_ref().filter(|_| !options.allow_duplicates) {
                if let Some(existing) = self.catalog().photo_by_content_hash(hash)? {
                    plan.duplicate_count += 1;
                    plan.items.push(PlannedImportItem {
                        source_path: cand.source_path.clone(),
                        destination_path: existing.file_path.clone(),
                        sidecars: Vec::new(),
                        action: PlannedImportAction::DuplicateContent {
                            existing_photo_id: Some(existing.photo_id),
                            existing_path: existing.file_path,
                        },
                        renamed: false,
                        auto_suffixed: false,
                    });
                    continue;
                }
                if let Some(earlier) = batch_hashes.get(hash.as_hex()) {
                    plan.duplicate_count += 1;
                    plan.items.push(PlannedImportItem {
                        source_path: cand.source_path.clone(),
                        destination_path: earlier.clone(),
                        sidecars: Vec::new(),
                        action: PlannedImportAction::DuplicateContent {
                            existing_photo_id: None,
                            existing_path: earlier.clone(),
                        },
                        renamed: false,
                        auto_suffixed: false,
                    });
                    continue;
                }
            }

            // 2. Add-in-place: no transfer or rename.
            if options.mode == ImportMode::AddInPlace {
                if let Some(ref hash) = cand.content_hash {
                    batch_hashes.insert(hash.as_hex().to_string(), cand.source_path.clone());
                }
                plan.ready_count += 1;
                plan.items.push(PlannedImportItem {
                    source_path: cand.source_path.clone(),
                    destination_path: cand.source_path.clone(),
                    sidecars: Vec::new(),
                    action: PlannedImportAction::Import,
                    renamed: false,
                    auto_suffixed: false,
                });
                continue;
            }

            // 3. Copy / Move / Managed: resolve subfolder, filename, sidecars, and collisions.
            let dest_root = cfg
                .destination_root
                .as_ref()
                .expect("validated non-AddInPlace destination");
            let orig_name = cand
                .source_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "photo".to_string());
            let tpl_item = TemplateItem {
                file_name: &orig_name,
                captured_at_unix: cand.metadata.timestamp_unix,
                file_mtime_unix: cand.file_mtime_unix,
                make: &cand.metadata.make,
                model: &cand.metadata.model,
            };

            let rel_sub = resolve_subfolder(
                &options.folder_organization,
                cfg.custom_folder_template.as_ref(),
                cand,
                &tpl_item,
                &options.rename_context,
                seq_offset,
            )?;
            let dest_dir = if rel_sub.as_os_str().is_empty() {
                dest_root.clone()
            } else {
                dest_root.join(rel_sub)
            };

            let base_filename = match &cfg.rename_template {
                Some(tpl) => tpl.render_filename(&tpl_item, &options.rename_context, seq_offset),
                None => orig_name.clone(),
            };

            let empty_vacating = HashSet::new();
            let resolved = resolve_collision_free_destination(
                &cand.source_path,
                &dest_dir,
                &base_filename,
                &cand.sidecars,
                options.collision_policy,
                &claimed_paths,
                &empty_vacating,
                &|p| Ok(self.catalog().photo_by_path(p)?.is_some()),
            )?;

            match resolved {
                Ok((dest_raw, sidecar_pairs, auto_suffixed)) => {
                    claimed_paths.insert(collision_key(&dest_raw));
                    for (_, sc_dest) in &sidecar_pairs {
                        claimed_paths.insert(collision_key(sc_dest));
                    }
                    if let Some(ref hash) = cand.content_hash {
                        batch_hashes.insert(hash.as_hex().to_string(), dest_raw.clone());
                    }
                    let dest_name = dest_raw
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let renamed = dest_name != orig_name;
                    plan.ready_count += 1;
                    plan.sidecar_count += sidecar_pairs.len();
                    seq_offset = seq_offset.saturating_add(1);
                    plan.items.push(PlannedImportItem {
                        source_path: cand.source_path.clone(),
                        destination_path: dest_raw,
                        sidecars: sidecar_pairs,
                        action: PlannedImportAction::Import,
                        renamed,
                        auto_suffixed,
                    });
                }
                Err(reason) => {
                    plan.collision_count += 1;
                    plan.items.push(PlannedImportItem {
                        source_path: cand.source_path.clone(),
                        destination_path: dest_dir.join(&base_filename),
                        sidecars: Vec::new(),
                        action: PlannedImportAction::Collision { reason },
                        renamed: base_filename != orig_name,
                        auto_suffixed: false,
                    });
                }
            }
        }

        for fail in &scan.scan_failures {
            plan.items.push(PlannedImportItem {
                source_path: fail.path.clone(),
                destination_path: fail.path.clone(),
                sidecars: Vec::new(),
                action: PlannedImportAction::Failure {
                    reason: fail.reason.clone(),
                },
                renamed: false,
                auto_suffixed: false,
            });
        }

        Ok(plan)
    }

    /// Convenience wrapper: scan `dir` and build a complete [`ImportPlan`] (including
    /// BLAKE3 content-hash duplicate detection).
    pub fn preview_import(&self, dir: &Path, options: &ImportOptions) -> Result<ImportPlan> {
        let scan = self.scan_import_folder(dir, options, /*compute_hashes=*/ true)?;
        self.plan_import_from_scan(&scan, options)
    }

    /// Build a live preview [`BatchRenamePlan`] for catalogued photos, without touching
    /// disk or the catalog.
    pub fn preview_batch_rename(
        &self,
        photo_ids: &[PhotoId],
        request: &BatchRenameRequest,
    ) -> Result<BatchRenamePlan> {
        let template = RenameTemplate::parse(&request.template)?;
        let mut records = Vec::with_capacity(photo_ids.len());
        for id in photo_ids {
            let rec = self
                .catalog()
                .photo(id)?
                .ok_or_else(|| Error::NotFound(format!("no photo with id {id} in this catalog")))?;
            let sidecars = if rec.file_path.is_file() {
                find_sidecars(&rec.file_path)
            } else {
                Vec::new()
            };
            records.push((rec, sidecars));
        }

        // First compute the set of existing source paths (and sidecars) that belong to
        // photos in this batch and will actually change names. Those paths will vacate
        // during the two-phase rename, so another photo in the same batch may take them
        // (e.g. shifting 001->002, 002->003 or swapping two names).
        let mut vacating_paths: HashSet<String> = HashSet::new();
        for (idx, (rec, sidecars)) in records.iter().enumerate() {
            if !rec.file_path.is_file() {
                continue;
            }
            let item = TemplateItem {
                file_name: &rec.file_name,
                captured_at_unix: rec.metadata.timestamp_unix,
                file_mtime_unix: rec.file_mtime_unix,
                make: &rec.metadata.make,
                model: &rec.metadata.model,
            };
            let target_name = template.render_filename(&item, &request.context, idx as u32);
            if target_name != rec.file_name {
                vacating_paths.insert(collision_key(&rec.file_path));
                for sc in sidecars {
                    vacating_paths.insert(collision_key(&sc.path));
                }
            }
        }

        let batch_id_set: HashSet<PhotoId> = photo_ids.iter().copied().collect();
        let mut claimed_paths: HashSet<String> = HashSet::new();
        let mut plan = BatchRenamePlan {
            items: Vec::with_capacity(records.len()),
            rename_count: 0,
            unchanged_count: 0,
            missing_count: 0,
            collision_count: 0,
            sidecar_count: 0,
        };

        // Pre-claim unchanged files so a renamed file cannot overwrite an unchanged one.
        for (idx, (rec, sidecars)) in records.iter().enumerate() {
            if !rec.file_path.is_file() {
                continue;
            }
            let item = TemplateItem {
                file_name: &rec.file_name,
                captured_at_unix: rec.metadata.timestamp_unix,
                file_mtime_unix: rec.file_mtime_unix,
                make: &rec.metadata.make,
                model: &rec.metadata.model,
            };
            let target_name = template.render_filename(&item, &request.context, idx as u32);
            if target_name == rec.file_name {
                claimed_paths.insert(collision_key(&rec.file_path));
                for sc in sidecars {
                    claimed_paths.insert(collision_key(&sc.path));
                }
            }
        }

        for (idx, (rec, sidecars)) in records.iter().enumerate() {
            let parent = rec
                .file_path
                .parent()
                .unwrap_or_else(|| Path::new(""))
                .to_path_buf();
            let item = TemplateItem {
                file_name: &rec.file_name,
                captured_at_unix: rec.metadata.timestamp_unix,
                file_mtime_unix: rec.file_mtime_unix,
                make: &rec.metadata.make,
                model: &rec.metadata.model,
            };
            let target_name = template.render_filename(&item, &request.context, idx as u32);
            let target_path = parent.join(&target_name);

            if !rec.file_path.is_file() {
                plan.missing_count += 1;
                plan.items.push(PlannedRenameItem {
                    photo_id: rec.photo_id,
                    old_path: rec.file_path.clone(),
                    new_path: target_path,
                    sidecars: Vec::new(),
                    action: PlannedRenameAction::Missing,
                    auto_suffixed: false,
                });
                continue;
            }

            if target_name == rec.file_name {
                plan.unchanged_count += 1;
                plan.items.push(PlannedRenameItem {
                    photo_id: rec.photo_id,
                    old_path: rec.file_path.clone(),
                    new_path: rec.file_path.clone(),
                    sidecars: Vec::new(),
                    action: PlannedRenameAction::Unchanged,
                    auto_suffixed: false,
                });
                continue;
            }

            let resolved = resolve_collision_free_destination(
                &rec.file_path,
                &parent,
                &target_name,
                sidecars,
                request.collision_policy,
                &claimed_paths,
                &vacating_paths,
                &|p| match self.catalog().photo_by_path(p)? {
                    Some(other) => Ok(!batch_id_set.contains(&other.photo_id)),
                    None => Ok(false),
                },
            )?;

            match resolved {
                Ok((new_raw, sc_pairs, auto_suffixed)) => {
                    claimed_paths.insert(collision_key(&new_raw));
                    for (_, sc_dest) in &sc_pairs {
                        claimed_paths.insert(collision_key(sc_dest));
                    }
                    plan.rename_count += 1;
                    plan.sidecar_count += sc_pairs.len();
                    plan.items.push(PlannedRenameItem {
                        photo_id: rec.photo_id,
                        old_path: rec.file_path.clone(),
                        new_path: new_raw,
                        sidecars: sc_pairs,
                        action: PlannedRenameAction::Rename,
                        auto_suffixed,
                    });
                }
                Err(reason) => {
                    plan.collision_count += 1;
                    plan.items.push(PlannedRenameItem {
                        photo_id: rec.photo_id,
                        old_path: rec.file_path.clone(),
                        new_path: target_path,
                        sidecars: Vec::new(),
                        action: PlannedRenameAction::Collision { reason },
                        auto_suffixed: false,
                    });
                }
            }
        }

        Ok(plan)
    }

    /// Execute a batch rename on disk and update the catalog atomically.
    ///
    /// Uses a two-phase filesystem rename (sources -> unique sibling temps -> final names)
    /// so overlapping in-batch renames (e.g. sequence shifts or swaps) and case-only
    /// renames on APFS succeed cleanly, with rollback if any filesystem rename fails.
    /// Photo IDs, edits, previews, ratings, labels, and keywords are preserved.
    pub fn batch_rename(
        &mut self,
        photo_ids: &[PhotoId],
        request: &BatchRenameRequest,
    ) -> Result<BatchRenameReport> {
        let plan = self.preview_batch_rename(photo_ids, request)?;
        let mut report = BatchRenameReport::default();

        let mut ops: Vec<PlannedRenameItem> = Vec::new();
        for item in plan.items {
            match item.action {
                PlannedRenameAction::Rename => ops.push(item),
                PlannedRenameAction::Unchanged => report.unchanged += 1,
                PlannedRenameAction::Missing => report.failures.push(ImportFailure {
                    path: item.old_path,
                    reason: "original file is missing on disk".into(),
                }),
                PlannedRenameAction::Collision { reason } => report.failures.push(ImportFailure {
                    path: item.old_path,
                    reason,
                }),
            }
        }

        if ops.is_empty() {
            return Ok(report);
        }

        // Flatten every RAW + sidecar move into `(src, tmp, dst)` triples.
        let mut file_moves: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
        for op in &ops {
            let parent = op.old_path.parent().ok_or_else(|| {
                Error::InvalidArgument(format!("{} has no parent directory", op.old_path.display()))
            })?;
            let tmp = unique_temp_path(parent, &op.new_path)?;
            file_moves.push((op.old_path.clone(), tmp, op.new_path.clone()));
            for (sc_old, sc_new) in &op.sidecars {
                let sc_parent = sc_old.parent().unwrap_or(parent);
                let sc_tmp = unique_temp_path(sc_parent, sc_new)?;
                file_moves.push((sc_old.clone(), sc_tmp, sc_new.clone()));
            }
        }

        // Phase 1: rename every source to its unique temporary sibling.
        let mut moved_to_tmp: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(file_moves.len());
        for (src, tmp, _) in &file_moves {
            if let Err(e) = fs::rename(src, tmp) {
                // Roll back everything already moved to tmp.
                for (orig, t) in moved_to_tmp.iter().rev() {
                    let _ = fs::rename(t, orig);
                }
                return Err(Error::io(src, format!("batch rename failed during staging: {e}")));
            }
            moved_to_tmp.push((src.clone(), tmp.clone()));
        }

        // Phase 2: rename every temporary sibling to its final destination without overwrite.
        let mut placed: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(file_moves.len());
        for (src, tmp, dst) in &file_moves {
            if let Err(e) = place_without_overwrite(tmp, dst) {
                // Roll back placed files to tmp, then all tmps back to original paths.
                for (_, t, d) in placed.iter().rev() {
                    let _ = fs::rename(d, t);
                }
                for (orig, t) in moved_to_tmp.iter().rev() {
                    let _ = fs::rename(t, orig);
                }
                return Err(Error::io(
                    dst,
                    format!("batch rename aborted (all files restored): {e}"),
                ));
            }
            placed.push((src.clone(), tmp.clone(), dst.clone()));
        }

        // Phase 3: update SQLite catalog atomically in one transaction.
        let db_updates: Vec<(PhotoId, PathBuf)> = ops
            .iter()
            .map(|op| (op.photo_id, op.new_path.clone()))
            .collect();
        if let Err(e) = self.catalog_mut_for_test().update_photo_paths(&db_updates) {
            // Roll back filesystem moves so disk and catalog stay consistent.
            let mut rollback_tmps = Vec::with_capacity(placed.len());
            for (src, tmp, dst) in placed.iter().rev() {
                if fs::rename(dst, tmp).is_ok() {
                    rollback_tmps.push((src, tmp));
                }
            }
            for (src, tmp) in rollback_tmps {
                let _ = fs::rename(tmp, src);
            }
            return Err(e);
        }

        for op in ops {
            let sc_count = op.sidecars.len();
            report.sidecars_renamed += sc_count;
            report.renamed.push(RenamedPhoto {
                photo_id: op.photo_id,
                old_path: op.old_path,
                new_path: op.new_path,
                sidecars_renamed: sc_count,
            });
        }

        Ok(report)
    }
}

/// Transfer a single RAW + its sidecars with full BLAKE3 verification.
///
/// Returns `(dest_sidecar_paths, verified_source_sidecar_paths)` on success. If any file
/// fails to copy or verify, every file already written to the destination for this photo is
/// removed before returning the error.
pub(crate) fn transfer_photo_and_sidecars(
    source_raw: &Path,
    dest_raw: &Path,
    source_hash: &ContentHash,
    source_size: u64,
    sidecars: &[(PathBuf, PathBuf)],
) -> Result<Vec<PathBuf>> {
    // 1. Copy and verify the RAW itself.
    verified_copy_file(source_raw, dest_raw, source_hash, source_size)?;

    // 2. Copy and verify every associated sidecar.
    let mut created_sidecars: Vec<PathBuf> = Vec::with_capacity(sidecars.len());
    for (sc_src, sc_dest) in sidecars {
        let sc_meta = match fs::metadata(sc_src) {
            Ok(m) => m,
            Err(e) => {
                cleanup_created(dest_raw, &created_sidecars);
                return Err(Error::io(sc_src, e));
            }
        };
        let sc_hash = match hash_file(sc_src) {
            Ok(h) => h,
            Err(e) => {
                cleanup_created(dest_raw, &created_sidecars);
                return Err(e);
            }
        };
        if let Err(e) = verified_copy_file(sc_src, sc_dest, &sc_hash, sc_meta.len()) {
            cleanup_created(dest_raw, &created_sidecars);
            return Err(e);
        }
        created_sidecars.push(sc_dest.clone());
    }
    Ok(created_sidecars)
}

fn cleanup_created(dest_raw: &Path, created_sidecars: &[PathBuf]) {
    for sc in created_sidecars {
        let _ = fs::remove_file(sc);
    }
    let _ = fs::remove_file(dest_raw);
}
