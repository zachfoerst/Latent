/*
 * latent.h — C ABI of the Latent core, consumed by the Qt desktop shell.
 *
 * GENERATED-BY-HAND from crates/latent-capi/src/lib.rs. The struct layouts below must
 * match the #[repr(C)] definitions there byte for byte. There is no cbindgen in the
 * dependency tree (see THIRD_PARTY_LICENSES.md for why), so the two are kept in step by
 * hand and checked by `latent_abi_version()` at startup: the shell refuses to run against
 * a core whose ABI version differs.
 *
 * Ownership rules:
 *   - Every `latent_*_open`/`latent_library_*` function that returns `void *` returns an
 *     opaque handle owned by the caller. Free it with the matching `latent_*_free`.
 *   - Pointers returned *into* a handle (`latent_render_rgb`, `latent_thumbnail_bytes`)
 *     are borrowed and stay valid only until that handle is freed.
 *   - `const char *` returned by the core points at memory owned by the handle and is
 *     valid until the next call on that handle, or until the handle is freed.
 *   - A plain `char *` returned by the core is caller-owned; free it with
 *     latent_string_free() exactly once.
 *   - Every function is safe to call with a NULL handle; it reports an error rather than
 *     crashing. No Rust panic can cross this boundary.
 */

#ifndef LATENT_H
#define LATENT_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* ABI version. Must match LATENT_ABI_VERSION checked by the shell at startup. */
#define LATENT_ABI_VERSION 12

/* Status codes. */
#define LATENT_OK 0
#define LATENT_ERR (-1)      /* failure; call latent_last_error() for the message */
#define LATENT_ABSENT (-2)   /* not an error: there is no such value */
#define LATENT_PANIC (-3)    /* an internal Rust panic was caught at the boundary */

/* Fixed buffer sizes. */
#define LATENT_PATH_MAX 1024
#define LATENT_REASON_MAX 512
#define LATENT_TEXT_MAX 256

/* Sort orders for latent_library_photos(). */
#define LATENT_SORT_CAPTURE_DESC 0
#define LATENT_SORT_CAPTURE_ASC 1
#define LATENT_SORT_FILE_NAME 2
#define LATENT_SORT_IMPORT_ORDER 3
#define LATENT_SORT_CAMERA 4
#define LATENT_SORT_RATING_DESC 5
#define LATENT_SORT_RATING_ASC 6
#define LATENT_SORT_COLOR_LABEL 7

/* Render intents, matching Little CMS's. */
#define LATENT_INTENT_RELATIVE_COLORIMETRIC 0
#define LATENT_INTENT_PERCEPTUAL 1
#define LATENT_INTENT_ABSOLUTE_COLORIMETRIC 2

/* Kinds of problem reported by an import run. */
#define LATENT_FAILURE_REJECTED 0    /* not catalogued at all */
#define LATENT_FAILURE_UNDECODABLE 1 /* catalogued, but the pixel data will not decode */
#define LATENT_FAILURE_PREVIEW 2     /* catalogued and decodable, preview unusable */
#define LATENT_FAILURE_COLLISION 3   /* destination or sidecar collided; not written */

/* Import modes (P2-8). */
#define LATENT_IMPORT_ADD_IN_PLACE 0
#define LATENT_IMPORT_COPY 1
#define LATENT_IMPORT_MOVE 2
#define LATENT_IMPORT_MANAGED 3

/* Destination folder organisation (P2-8). */
#define LATENT_ORG_FLAT 0
#define LATENT_ORG_PRESERVE_RELATIVE 1
#define LATENT_ORG_DATE_YMD 2
#define LATENT_ORG_DATE_YM 3
#define LATENT_ORG_PROJECT 4
#define LATENT_ORG_DATE_PROJECT 5
#define LATENT_ORG_CUSTOM 6

/* Collision handling (never overwrites). */
#define LATENT_COLLISION_FAIL 0
#define LATENT_COLLISION_AUTO_SUFFIX 1

/* Planned import actions for live preview. */
#define LATENT_PLAN_IMPORT 0
#define LATENT_PLAN_DUPLICATE_PATH 1
#define LATENT_PLAN_DUPLICATE_CONTENT 2
#define LATENT_PLAN_COLLISION 3
#define LATENT_PLAN_FAILURE 4

/* Planned batch-rename actions for live preview. */
#define LATENT_RENAME_APPLY 0
#define LATENT_RENAME_UNCHANGED 1
#define LATENT_RENAME_MISSING 2
#define LATENT_RENAME_COLLISION 3

typedef struct LatentImportOptions {
    int32_t recursive;
    int32_t include_hidden;
    int32_t extract_previews;
    int32_t attempt_unknown_extensions;
    int32_t verify_decode;
    int32_t render_missing_thumbnails;
    int32_t mode;
    int32_t folder_organization;
    int32_t collision_policy;
    int32_t allow_delete_source;
    int32_t sequence_start;
    int32_t sequence_padding;
    const char *destination;
    const char *custom_folder_template;
    const char *rename_template;
    const char *custom_text;
    const char *client;
    const char *project;
    const char *session;
    int32_t allow_duplicates; /* distinct paths only */
} LatentImportOptions;

typedef struct LatentImportCounts {
    int32_t visited;
    int32_t imported;
    int32_t duplicates;
    int32_t collisions;
    int32_t failures;
    int32_t skipped_not_raw;
    int32_t previews_cached;
    int32_t previews_unavailable;
    int32_t decode_failures;
    int32_t preview_failures;
    int32_t sidecars_transferred;
    int32_t sources_deleted;
    double elapsed_seconds;
} LatentImportCounts;

typedef struct LatentImportPlanCounts {
    int32_t visited;
    int32_t skipped_not_raw;
    int32_t ready;
    int32_t duplicates;
    int32_t collisions;
    int32_t failures;
    int32_t sidecars;
    int32_t requires_move_consent;
} LatentImportPlanCounts;

typedef struct LatentPlannedImportItem {
    char source_path[LATENT_PATH_MAX];
    char destination_path[LATENT_PATH_MAX];
    char detail[LATENT_REASON_MAX];
    int32_t action;
    int32_t sidecar_count;
    int32_t renamed;
    int32_t auto_suffixed;
} LatentPlannedImportItem;

typedef struct LatentBatchRenameRequest {
    const char *template_str;
    const char *custom_text;
    const char *client;
    const char *project;
    const char *session;
    int32_t sequence_start;
    int32_t sequence_padding;
    int32_t collision_policy;
} LatentBatchRenameRequest;

typedef struct LatentBatchRenamePlanCounts {
    int32_t to_rename;
    int32_t unchanged;
    int32_t missing;
    int32_t collisions;
    int32_t sidecars;
} LatentBatchRenamePlanCounts;

typedef struct LatentPlannedRenameItem {
    char photo_id[33];
    char old_path[LATENT_PATH_MAX];
    char new_path[LATENT_PATH_MAX];
    char detail[LATENT_REASON_MAX];
    int32_t action;
    int32_t sidecar_count;
    int32_t auto_suffixed;
} LatentPlannedRenameItem;

typedef struct LatentBatchRenameCounts {
    int32_t renamed;
    int32_t unchanged;
    int32_t sidecars_renamed;
    int32_t failures;
} LatentBatchRenameCounts;

typedef struct LatentFailure {
    char path[LATENT_PATH_MAX];
    char reason[LATENT_REASON_MAX];
    int32_t kind;
} LatentFailure;

typedef struct LatentPhotoSummary {
    char photo_id[33];
    char file_name[LATENT_TEXT_MAX];
    char path[LATENT_PATH_MAX];
    char camera[LATENT_TEXT_MAX];
    int64_t captured_at_unix;
    int32_t has_captured_at;
    int32_t width;
    int32_t height;
    double megapixels;
    int32_t online;
    int32_t has_preview;
    int32_t raw_bits;
    int32_t rating;        /* 0-5 stars, 0 = unrated */
    int32_t color_label;   /* 0 = none, 1-5 = red/orange/yellow/green/blue */
    int32_t pick_flag;     /* -1 = reject, 0 = unflagged, 1 = pick */
} LatentPhotoSummary;

/* Filter criteria for the photo list. All fields are optional; set the corresponding
 * `has_*` flag to enable a constraint. Multiple constraints are ANDed together. */
typedef struct LatentPhotoFilter {
    int32_t has_min_rating;
    int32_t min_rating;       /* 0-5; only photos with at least this many stars */
    int32_t has_color_label;
    int32_t color_label;      /* 0-5; only photos with exactly this label */
    int32_t has_pick_flag;
    int32_t pick_flag;        /* -1, 0, or 1; only photos with this flag */
    int32_t exclude_rejected; /* non-zero to hide pick_flag == -1 photos */
    /* Keywords: comma-separated UTF-8 string, or NULL for no keyword filter.
     * A photo matches if it has *any* of the listed keywords (OR). */
    const char *any_keyword_csv;
    /* Text search: matches against filename, camera make/model, and keywords.
     * Case-insensitive substring match. NULL or empty string means no search. */
    const char *search_text;
} LatentPhotoFilter;

/* latent-edit/v2 units (ABI 8): look index (0=neutral, 1=standard, 2=portrait, 3=vivid);
 * exposure in stops -5..+5; temperature, tint, contrast, highlights, shadows, whites,
 * blacks, saturation and clarity -100..+100; levels (black 0..0.98, gamma 0.1..5.0,
 * white 0.02..1.0); sharpening (amount 0..150, radius 0.5..3.0, threshold 0..50);
 * noise reduction (luma/chroma 0..100); 8-band HSL (R,O,Y,G,A,B,P,M); luma/RGB curves
 * (up to 16 [x,y] knots in 0..1). Zero-initialised structs represent exact identity. */
typedef struct LatentEditState {
    int32_t look;
    float exposure_stops;
    float temperature;
    float tint;
    float contrast;
    float highlights;
    float shadows;
    float whites;
    float blacks;
    float saturation;
    float levels_black;
    float levels_gamma;
    float levels_white;
    float clarity;
    float sharpen_amount;
    float sharpen_radius;
    float sharpen_threshold;
    float luma_nr;
    float chroma_nr;
    float hsl_hue[8];
    float hsl_sat[8];
    float hsl_lum[8];
    int32_t curve_luma_len;
    float curve_luma_x[16];
    float curve_luma_y[16];
    int32_t curve_red_len;
    float curve_red_x[16];
    float curve_red_y[16];
    int32_t curve_green_len;
    float curve_green_x[16];
    float curve_green_y[16];
    int32_t curve_blue_len;
    float curve_blue_x[16];
    float curve_blue_y[16];
    float optics_distortion;
    float optics_distortion_k2;
    float optics_vignette;
    float optics_vignette_midpoint;
    float optics_ca_red;
    float optics_ca_blue;
    float optics_defringe_purple;
    float optics_defringe_green;
    int32_t optics_disable_auto_scale;
    float crop_x;
    float crop_y;
    float crop_width;
    float crop_height;
    int32_t crop_enabled;
} LatentEditState;

typedef struct LatentEditPosition {
    int32_t history_len;
    int32_t cursor;
    int32_t can_undo;
    int32_t can_redo;
} LatentEditPosition;

typedef struct LatentEditInfo {
    LatentEditState state;
    int64_t revision;              /* edit-store revision now current; 0 = never edited */
    char origin[LATENT_TEXT_MAX];  /* "desktop", a device id, or "" when unedited */
    int32_t from_device;           /* non-zero when the applied state came from a phone */
} LatentEditInfo;

typedef struct LatentRenderRequest {
    int32_t preview_quality;
    float exposure_stops;
    int32_t fixed_reference_white;
    float reference_white;
    int32_t intent;
    /* 0 = fast 8-bit encoded display transform (default), 1 = high precision 16-bit linear. */
    int32_t precision;
    /* Edit state to apply instead of the stored one; NULL means "use what is stored". */
    const LatentEditState *edits_override;
    /* Longest edge of an interactive preview. 0 keeps the default viewer proxy. */
    int32_t max_edge;
} LatentRenderRequest;

typedef struct LatentExportReport {
    int64_t bytes;
    int32_t width;
    int32_t height;
    char format[LATENT_TEXT_MAX];
    char embedded_profile[LATENT_TEXT_MAX];
} LatentExportReport;

typedef struct LatentPreferences {
    int32_t memory_budget_mb;      /* 0 = automatic */
    int32_t thumbnail_max_edge;
    int32_t thumbnail_quality;
    int32_t render_thumbnails_on_import;
    int32_t disk_cache_limit_mb;   /* 0 = unlimited */
    int32_t background_concurrency; /* 1–32 */
} LatentPreferences;

typedef struct LatentCacheStats {
    int32_t rows;
    int32_t files;
    int64_t bytes;
} LatentCacheStats;

typedef struct LatentAvailability {
    int32_t checked;
    int32_t online;
    int32_t missing;
} LatentAvailability;

/* ---- global ---- */
int32_t latent_abi_version(void);
const char *latent_version(void);
int32_t latent_last_error(char *buf, size_t buf_len);
void latent_string_free(char *s);
int32_t latent_default_catalog_path(char *buf, size_t buf_len);
int32_t latent_default_asset_dir(char *buf, size_t buf_len);
int32_t latent_default_sessions_root(char *buf, size_t buf_len);
int32_t latent_default_managed_originals_dir(char *buf, size_t buf_len);

/* Session folder codes. */
#define LATENT_SESSION_CAPTURE 0
#define LATENT_SESSION_SELECTS 1
#define LATENT_SESSION_OUTPUT 2
#define LATENT_SESSION_TRASH 3

/* ---- library lifecycle ---- */
void *latent_library_open(const char *catalog_path, const char *asset_dir,
                          const uint8_t *display_icc, size_t display_icc_len);
void *latent_library_open_session(const char *session_dir,
                                  const uint8_t *display_icc, size_t display_icc_len);
/* Highlight mode for every decode this handle starts (renders, exports, generated
 * thumbnails, smart previews): the CLI's --highlight names. Defaults to "clip"; not stored. */
int32_t latent_library_set_highlight(void *handle, const char *mode);
int32_t latent_session_create(const char *sessions_root, const char *name,
                              char *out_path, size_t out_len);
int32_t latent_library_is_session(void *handle);
int32_t latent_library_session_name(void *handle, char *buf, size_t buf_len);
void *latent_library_photos_in_folder(void *handle, int32_t folder, int32_t sort);
int32_t latent_library_move_to_folder(void *handle, const char *photo_id, int32_t folder);
void *latent_library_import_into_capture(void *handle, const char *directory,
                                         const LatentImportOptions *options);
void latent_library_free(void *handle);
const char *latent_library_diagnostics(void *handle);
const char *latent_library_display_profile(void *handle);
int32_t latent_library_set_display_icc(void *handle, const uint8_t *display_icc,
                                       size_t display_icc_len);

/* ---- import ---- */
void *latent_library_import_folder(void *handle, const char *directory,
                                   const LatentImportOptions *options);
int32_t latent_import_report_counts(void *report, LatentImportCounts *out);
const char *latent_import_report_summary(void *report);
int32_t latent_import_report_failure_count(void *report);
int32_t latent_import_report_failure(void *report, int32_t index, LatentFailure *out);
void latent_import_report_free(void *report);

/* ---- import scan & live preview ---- */
void *latent_library_scan_import(void *handle, const char *directory,
                                 const LatentImportOptions *options, int32_t compute_hashes);
void latent_import_scan_free(void *scan);
void *latent_library_plan_import(void *handle, void *scan, const LatentImportOptions *options);
const char *latent_import_plan_summary(void *plan);
int32_t latent_import_plan_counts(void *plan, LatentImportPlanCounts *out);
int32_t latent_import_plan_item_count(void *plan);
int32_t latent_import_plan_item_at(void *plan, int32_t index, LatentPlannedImportItem *out);
void latent_import_plan_free(void *plan);

/* ---- batch rename ---- */
void *latent_library_preview_batch_rename(void *handle, const char *const *photo_ids, int32_t count,
                                          const LatentBatchRenameRequest *request);
const char *latent_batch_rename_plan_summary(void *plan);
int32_t latent_batch_rename_plan_counts(void *plan, LatentBatchRenamePlanCounts *out);
int32_t latent_batch_rename_plan_item_count(void *plan);
int32_t latent_batch_rename_plan_item_at(void *plan, int32_t index, LatentPlannedRenameItem *out);
void latent_batch_rename_plan_free(void *plan);
void *latent_library_batch_rename(void *handle, const char *const *photo_ids, int32_t count,
                                  const LatentBatchRenameRequest *request);
const char *latent_batch_rename_report_summary(void *report);
int32_t latent_batch_rename_report_counts(void *report, LatentBatchRenameCounts *out);
int32_t latent_batch_rename_report_failure_count(void *report);
int32_t latent_batch_rename_report_failure(void *report, int32_t index, LatentFailure *out);
void latent_batch_rename_report_free(void *report);

/* ---- photo list ---- */
void *latent_library_photos(void *handle, int32_t sort);
void *latent_library_photos_filtered(void *handle, int32_t sort, const LatentPhotoFilter *filter);
int32_t latent_photo_list_count(void *list);
int32_t latent_photo_list_at(void *list, int32_t index, LatentPhotoSummary *out);
void latent_photo_list_free(void *list);

/* ---- photo metadata ---- */
int32_t latent_library_set_rating(void *handle, const char *photo_id, int32_t rating);
int32_t latent_library_set_color_label(void *handle, const char *photo_id, int32_t label);
int32_t latent_library_set_pick_flag(void *handle, const char *photo_id, int32_t flag);
int32_t latent_library_add_keyword(void *handle, const char *photo_id, const char *keyword);
int32_t latent_library_remove_keyword(void *handle, const char *photo_id, const char *keyword);
char *latent_library_get_keywords(void *handle, const char *photo_id);

/* ---- collections ---- */
typedef struct LatentCollectionSummary {
    int64_t collection_id;
    char name[LATENT_TEXT_MAX];
    int32_t sort_order;
    int64_t created_at_unix;
    int64_t updated_at_unix;
} LatentCollectionSummary;

void *latent_library_collections(void *handle);
int32_t latent_collection_list_count(void *list);
int32_t latent_collection_list_at(void *list, int32_t index, LatentCollectionSummary *out);
void latent_collection_list_free(void *list);
char *latent_collection_filter_json(void *handle, int64_t collection_id);
int64_t latent_library_create_collection(void *handle, const char *name, const char *filter_json, int32_t sort_order);
int32_t latent_library_update_collection(void *handle, int64_t collection_id, const char *name, const char *filter_json, int32_t sort_order);
int32_t latent_library_delete_collection(void *handle, int64_t collection_id);
void *latent_library_collection_photos(void *handle, int64_t collection_id);

/* ---- advanced features ---- */
void *latent_library_find_duplicates(void *handle);
const char *latent_duplicate_groups_string(void *handle);
void latent_duplicate_groups_free(void *handle);
int32_t latent_library_choose_keeper(void *handle, const char *photo_id);
int32_t latent_library_is_keeper(void *handle, const char *photo_id);
int32_t latent_library_relink_photo(void *handle, const char *photo_id, const char *new_path);
/* ---- thumbnails (embedded camera previews) ---- */
void *latent_library_thumbnail(void *handle, const char *photo_id);
int32_t latent_thumbnail_info(void *thumb, int32_t *width, int32_t *height, char *format_buf,
                              size_t format_len, char *provenance_buf, size_t provenance_len);
const uint8_t *latent_thumbnail_bytes(void *thumb, size_t *out_len);
void latent_thumbnail_free(void *thumb);

/* ---- rendering ---- */
void *latent_library_render(void *handle, const char *photo_id,
                            const LatentRenderRequest *request);
void *latent_library_render_path(void *handle, const char *path,
                                 const LatentRenderRequest *request);
int32_t latent_render_size(void *render, int32_t *width, int32_t *height);
const uint8_t *latent_render_rgb(void *render, size_t *out_len);
const char *latent_render_report(void *render);
int32_t latent_render_is_latent_pipeline(void *render);
void latent_render_free(void *render);

/* ---- edits ---- */
int32_t latent_library_edit(void *handle, const char *photo_id, LatentEditState *out);
int32_t latent_library_set_edit(void *handle, const char *photo_id,
                                const LatentEditState *state, const LatentEditState *base, int64_t *out_revision);
int32_t latent_library_reset_edit(void *handle, const char *photo_id, int64_t *out_revision);
int32_t latent_library_undo(void *handle, const char *photo_id, LatentEditState *out);
int32_t latent_library_redo(void *handle, const char *photo_id, LatentEditState *out);
int32_t latent_library_edit_position(void *handle, const char *photo_id, LatentEditPosition *out);
int32_t latent_library_edit_info(void *handle, const char *photo_id, LatentEditInfo *out);
/* Moves whenever any edit changes in the shared edit store, from any process. */
int32_t latent_library_edit_change_seq(void *handle, int64_t *out);
/* LATENT_ABSENT when the file records no usable as-shot white balance. */
int32_t latent_library_as_shot_kelvin(void *handle, const char *photo_id, double *out_kelvin);
double latent_kelvin_label(double as_shot_kelvin, double temperature);

/* ---- metadata & XMP sidecars ---- */
char *latent_library_metadata_json(void *handle, const char *photo_id);
int32_t latent_library_set_descriptive_metadata_json(void *handle, const char *photo_id,
                                                     const char *iptc_json);
char *latent_library_write_xmp_sidecar(void *handle, const char *photo_id);
int32_t latent_library_read_xmp_sidecar(void *handle, const char *photo_id, int32_t *out_found);
int32_t latent_library_auto_write_xmp(void *handle, int32_t *out_enabled);
int32_t latent_library_set_auto_write_xmp(void *handle, int32_t enabled);

/* ---- export ---- */
#define LATENT_EXPORT_JPEG 0
#define LATENT_EXPORT_TIFF8 1
#define LATENT_EXPORT_TIFF16 2
#define LATENT_EXPORT_PROFILE_SRGB 0
#define LATENT_EXPORT_PROFILE_DISPLAY_P3 1
#define LATENT_EXPORT_PROFILE_ADOBE_RGB 2
#define LATENT_EXPORT_PROFILE_PROPHOTO 3
#define LATENT_META_ALL 0
#define LATENT_META_NO_LOCATION 1
#define LATENT_META_COPYRIGHT_ONLY 2
#define LATENT_META_STRIP_ALL 3
int32_t latent_library_export(void *handle, const char *photo_id, const char *dest,
                              int32_t format, int32_t jpeg_quality, LatentExportReport *out);
int32_t latent_library_export_with_metadata(void *handle, const char *photo_id, const char *dest,
                                            int32_t format, int32_t jpeg_quality,
                                            int32_t metadata_policy, int32_t export_profile,
                                            LatentExportReport *out);

/* ---- preferences and cache ---- */
int32_t latent_library_preferences(void *handle, LatentPreferences *out);
int32_t latent_library_set_preferences(void *handle, const LatentPreferences *prefs);
int32_t latent_library_cache_stats(void *handle, LatentCacheStats *out);
int32_t latent_library_clear_cache(void *handle, LatentCacheStats *out_before);

/* ---- availability ---- */
int32_t latent_library_refresh_availability(void *handle, LatentAvailability *out);

/* ---- backups, integrity & restore (P2-11) ---- */
typedef struct LatentBackupEntry {
    char path[LATENT_PATH_MAX];
    char backup_id[LATENT_TEXT_MAX];
    char trigger[32];
    int64_t created_at_unix;
    int64_t total_bytes;
    int32_t photo_count;
    int32_t edit_revision_count;
    int32_t schema_version;
} LatentBackupEntry;

typedef struct LatentBackupPolicy {
    int32_t auto_backup_enabled;
    int32_t interval_hours;
    int32_t retention_count;
} LatentBackupPolicy;

int32_t latent_library_check_health(void *handle, char *buf, size_t buf_len);
int32_t latent_library_backup_policy(void *handle, LatentBackupPolicy *out);
int32_t latent_library_set_backup_policy(void *handle, const LatentBackupPolicy *policy);
int32_t latent_library_create_backup(void *handle, const char *dest_dir, LatentBackupEntry *out);
int32_t latent_library_maybe_auto_backup(void *handle, LatentBackupEntry *out);
void *latent_library_list_backups(void *handle, const char *dest_dir);
int32_t latent_backup_list_count(void *list);
int32_t latent_backup_list_at(void *list, int32_t index, LatentBackupEntry *out);
void latent_backup_list_free(void *list);
int32_t latent_backup_verify(const char *backup_dir, char *summary_buf, size_t summary_len);
int32_t latent_backup_restore(const char *backup_dir, const char *catalog_path,
                              const char *asset_dir, char *summary_buf, size_t summary_len);

/* ---- sync management (P3-5) ---- */
typedef struct LatentSyncPairing {
    int64_t id;
    char device_id[LATENT_TEXT_MAX];
    char device_name[LATENT_TEXT_MAX];
    int64_t created_at;
} LatentSyncPairing;

typedef struct LatentSyncDevice {
    char device_id[LATENT_TEXT_MAX];
    char name[LATENT_TEXT_MAX];
    char status[32];
    int64_t last_seen;
} LatentSyncDevice;

typedef struct LatentSyncConflict {
    int64_t conflict_id;
    char asset_id[LATENT_TEXT_MAX];
    char field[64];
    char server_value[LATENT_TEXT_MAX];
    char incoming_value[LATENT_TEXT_MAX];
    char state[32];
    int64_t server_revision;
} LatentSyncConflict;

typedef struct LatentSyncAsset {
    char asset_id[LATENT_TEXT_MAX];
    char file_name[LATENT_TEXT_MAX];
    int32_t shared;
    int64_t revision;
} LatentSyncAsset;

int32_t latent_library_sync_fingerprint(void *handle, char *buf, size_t buf_len);
void *latent_library_sync_pending(void *handle);
int32_t latent_library_sync_approve(void *handle, int64_t request_id, const char *code);
int32_t latent_library_sync_deny(void *handle, int64_t request_id);
void *latent_library_sync_devices(void *handle);
int32_t latent_library_sync_revoke(void *handle, const char *device_prefix);
void *latent_library_sync_conflicts(void *handle, int32_t open_only);
int32_t latent_library_sync_resolve(void *handle, int64_t conflict_id, int32_t take_device);
void *latent_library_sync_assets(void *handle);
int32_t latent_library_sync_share(void *handle, const char *photo_id, uint32_t long_edge);
int32_t latent_library_sync_unshare(void *handle, const char *asset_id);

int32_t latent_sync_pairing_list_count(void *list);
int32_t latent_sync_pairing_list_at(void *list, int32_t index, LatentSyncPairing *out);
void latent_sync_pairing_list_free(void *list);
int32_t latent_sync_device_list_count(void *list);
int32_t latent_sync_device_list_at(void *list, int32_t index, LatentSyncDevice *out);
void latent_sync_device_list_free(void *list);
int32_t latent_sync_conflict_list_count(void *list);
int32_t latent_sync_conflict_list_at(void *list, int32_t index, LatentSyncConflict *out);
void latent_sync_conflict_list_free(void *list);
int32_t latent_sync_asset_list_count(void *list);
int32_t latent_sync_asset_list_at(void *list, int32_t index, LatentSyncAsset *out);
void latent_sync_asset_list_free(void *list);

/* ---- P4/P5 workflow: presets, LUTs, recipes, copies, snapshots, compare ---- */
char *latent_library_presets_json(void *handle);
int64_t latent_library_apply_preset(void *handle, const char *photo_id, const char *preset_id);
int32_t latent_library_save_preset_from_photo(void *handle, const char *photo_id, const char *name);
int32_t latent_library_import_preset(void *handle, const char *path);
int32_t latent_library_delete_preset(void *handle, const char *preset_id);
char *latent_library_recipes_json(void *handle);
int32_t latent_library_export_recipe(void *handle, const char *photo_id, const char *dest,
                                     const char *recipe_id, LatentExportReport *out);
char *latent_library_batch_export_json(void *handle, const char *photo_ids_csv, const char *dest_dir,
                                       const char *recipe_id);
int32_t latent_library_set_lut(void *handle, const char *photo_id, const char *path, float intensity,
                               const char *color_space);
int32_t latent_library_clear_lut(void *handle, const char *photo_id);
char *latent_library_lut_json(void *handle, const char *photo_id);
int32_t latent_library_create_virtual_copy(void *handle, const char *photo_id, char *out_id);
char *latent_library_snapshots_json(void *handle, const char *photo_id);
int32_t latent_library_save_snapshot(void *handle, const char *photo_id, const char *name);
int64_t latent_library_restore_snapshot(void *handle, const char *photo_id, const char *snapshot_id);
char *latent_library_edit_json(void *handle, const char *photo_id);
int64_t latent_library_paste_adjustments(void *handle, const char *photo_id, const char *params_json);
char *latent_library_compare_before_after_json(void *handle, const char *photo_id,
                                               const char *side_by_side_png);
char *latent_library_compare_reference_json(void *handle, const char *photo_id,
                                            const char *reference_png, const char *side_by_side_png);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* LATENT_H */
