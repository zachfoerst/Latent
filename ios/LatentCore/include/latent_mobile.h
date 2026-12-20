/*
 * latent_mobile.h — C ABI of the Latent iPhone core (crates/latent-mobile).
 *
 * Hand-maintained mirror of crates/latent-mobile/src/lib.rs. The app checks
 * latent_m_abi_version() == LATENT_M_ABI_VERSION at launch and refuses to run on a
 * mismatch. Structured values are UTF-8 JSON strings; see the Rust docs for shapes.
 *
 * Ownership: every char* returned (including *err out-params) is freed with
 * latent_m_string_free; images with latent_m_image_free.
 */
#ifndef LATENT_MOBILE_H
#define LATENT_MOBILE_H

#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

#define LATENT_M_ABI_VERSION 5

typedef struct LatentMobile LatentMobile;
typedef struct LatentMPairing LatentMPairing;

typedef struct LatentMImage {
    uint32_t width;
    uint32_t height;
    uint8_t *rgba; /* width*height*4, alpha 255 */
    size_t len;
} LatentMImage;

uint32_t latent_m_abi_version(void);
void latent_m_string_free(char *s);
char *latent_m_generate_identity(void);

LatentMobile *latent_m_open(const char *dir, const char *identity_hex, const char *device_name, char **err);
void latent_m_close(LatentMobile *h);

char *latent_m_status_json(const LatentMobile *h, char **err);
char *latent_m_assets_json(const LatentMobile *h, char **err);
char *latent_m_conflicts_json(const LatentMobile *h, char **err);
char *latent_m_get_params(const LatentMobile *h, const char *asset, char **err);
int32_t latent_m_set_params(const LatentMobile *h, const char *asset, const char *params_json, char **err);
char *latent_m_history_json(const LatentMobile *h, const char *asset, char **err);
char *latent_m_undo(const LatentMobile *h, const char *asset, char **err);
char *latent_m_redo(const LatentMobile *h, const char *asset, char **err);
int32_t latent_m_set_culling(const LatentMobile *h, const char *asset, const char *culling_json, char **err);
double latent_m_kelvin_label(double as_shot_kelvin, double temperature);

char *latent_m_preview_metadata(const LatentMobile *h, const char *asset, char **err);
/* space: 0 = sRGB, 1 = Display P3 */
int32_t latent_m_render(const LatentMobile *h, const char *asset, const char *params_json, uint32_t max_w,
                        uint32_t max_h, int32_t space, LatentMImage *out, char **err);
void latent_m_image_free(LatentMImage *img);

/* code_out contains "<request-id> <six-digit-code>". */
LatentMPairing *latent_m_pair_begin(const LatentMobile *h, const char *address, char **code_out, char **err);
char *latent_m_pair_wait(const LatentMobile *h, LatentMPairing *session, char **err);
void latent_m_pair_cancel(LatentMPairing *session);

/* address may be NULL (last working address). On failure *err is a JSON {"kind","message"}. */
char *latent_m_sync(const LatentMobile *h, const char *address, char **err);
int32_t latent_m_resolve_conflict(const LatentMobile *h, int64_t conflict_id, int32_t keep_device, char **err);
int32_t latent_m_forget_server(const LatentMobile *h, char **err);
char *latent_m_known_servers_json(const LatentMobile *h, char **err);
int32_t latent_m_activate_server(const LatentMobile *h, const char *public_key, char **err);
int32_t latent_m_remove_known_server(const LatentMobile *h, const char *public_key, char **err);
int32_t latent_m_discard_outbox(const LatentMobile *h, char **err);

/* On-device local photo import (color_space: 0 = sRGB, 1 = Display P3). Returns asset_id. */
char *latent_m_import_local(const LatentMobile *h, const char *file_name, uint32_t width, uint32_t height,
                            const uint8_t *rgba, size_t rgba_len, int32_t color_space,
                            const char *meta_json, char **err);
int32_t latent_m_delete_local(const LatentMobile *h, const char *asset, char **err);

/* Built-in presets and copy/paste adjustments (ABI 5). */
char *latent_m_presets_json(char **err);
char *latent_m_apply_preset(const LatentMobile *h, const char *asset, const char *preset_id, char **err);
char *latent_m_paste_adjustments(const LatentMobile *h, const char *asset, const char *params_json, char **err);

#ifdef __cplusplus
}
#endif
#endif
