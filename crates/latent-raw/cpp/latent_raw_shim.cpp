/*
 * Latent <-> LibRaw shim.
 *
 * LibRaw is a C++ library. This file is the only place in Latent that includes its
 * headers or touches its types; it re-exports a narrow C ABI of plain structs, opaque
 * handles and integer status codes so that the Rust side needs no C++ awareness and no
 * generated bindings.
 *
 * Two invariants matter here:
 *
 *   1. No C++ exception may ever cross into Rust. Every entry point is wrapped in
 *      try/catch and reports LATENT_RAW_ERR_ENGINE instead. An escaping exception
 *      through an `extern "C"` frame is undefined behaviour, not an error message.
 *   2. The shim never opens a file for writing and never writes next to a source file.
 *      LibRaw is used read-only; the "originals are never modified" guarantee is
 *      asserted by the integration test rather than trusted.
 *
 * Colour pipeline contract (see docs/decisions/0002-working-space.md):
 * the decoder is configured to emit *linear* 16-bit ProPhoto RGB with no automatic
 * brightening, so that black level, white balance and the camera matrix have been
 * applied by LibRaw's proven demosaic, and everything downstream of that is Latent's
 * own deterministic colour math.
 */

#include <libraw.h>

#include <cstdarg>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <new>

/* --------------------------------------------------------------------------- */
/* Status codes returned to Rust. Positive and Latent-specific so they can never  */
/* be confused with LibRaw's own negative codes.                                 */
/* --------------------------------------------------------------------------- */
enum {
    LATENT_RAW_OK = 0,
    LATENT_RAW_ERR_UNSUPPORTED = 1, /* not a RAW/still format LibRaw recognises */
    LATENT_RAW_ERR_MALFORMED = 2,   /* right shape, corrupt or truncated contents */
    LATENT_RAW_ERR_IO = 3,          /* cannot read the file at all */
    LATENT_RAW_ERR_MEMORY = 4,      /* allocation failure */
    LATENT_RAW_ERR_ENGINE = 5,      /* any other decoder failure */
    LATENT_RAW_ERR_STATE = 6,       /* called out of order, or null handle */
    LATENT_RAW_ERR_NO_THUMBNAIL = 7,/* file has no usable embedded preview */
    LATENT_RAW_ERR_CANCELLED = 8    /* decode was cancelled */
};

/* Where the decoder writes its output colour space. Latent only ever asks for linear
 * ProPhoto today; the field exists so the choice is explicit and testable rather than
 * buried in a constant. */
enum {
    LATENT_RAW_OUTPUT_PROPHOTO_LINEAR = 4,
    LATENT_RAW_OUTPUT_SRGB = 1,
    LATENT_RAW_OUTPUT_ADOBE_RGB = 2,
    LATENT_RAW_OUTPUT_WIDE_GAMUT = 3,
    LATENT_RAW_OUTPUT_XYZ = 5
};

/* Thumbnail payload formats, mirroring LibRaw's own numbering so Rust can label an
 * embedded preview accurately instead of assuming JPEG. */
enum {
    LATENT_RAW_THUMB_UNKNOWN = 0,
    LATENT_RAW_THUMB_JPEG = 1,
    LATENT_RAW_THUMB_BITMAP = 2,
    LATENT_RAW_THUMB_BITMAP16 = 3,
    LATENT_RAW_THUMB_LAYER = 4,
    LATENT_RAW_THUMB_ROLLEI = 5,
    LATENT_RAW_THUMB_H265 = 6,
    LATENT_RAW_THUMB_JPEGXL = 7
};

/* --------------------------------------------------------------------------- */
/* Plain-data structs crossing the boundary.                                    */
/* --------------------------------------------------------------------------- */

/* Fixed-size strings so the struct layout is identical in C++ and Rust and no
 * allocation ownership has to be negotiated for metadata. */
#define LATENT_RAW_STR_SMALL 64
#define LATENT_RAW_STR_MED 128

typedef struct LatentRawInfo {
    char make[LATENT_RAW_STR_SMALL];
    char model[LATENT_RAW_STR_SMALL];
    char normalized_make[LATENT_RAW_STR_SMALL];
    char normalized_model[LATENT_RAW_STR_SMALL];
    char software[LATENT_RAW_STR_SMALL];
    char lens[LATENT_RAW_STR_MED];
    char decoder[LATENT_RAW_STR_SMALL];
    /* LibRaw `cdesc`: the decoder's reported output colour order. This is NOT the Bayer
     * CFA layout -- LibRaw reports "RGBG" for Bayer data whatever the mosaic order. The
     * layout itself is in `filters`. */
    char colour_order[8];

    float iso_speed;
    float shutter_seconds;
    float aperture;
    float focal_length_mm;
    int64_t timestamp_unix; /* 0 when the file records no capture time */
    int has_timestamp;

    uint32_t width;  /* visible, after the decoder's own crop */
    uint32_t height;
    uint32_t raw_width;  /* full sensor area including masked pixels */
    uint32_t raw_height;
    uint32_t colors;
    uint32_t raw_bits;
    uint32_t black_level; /* LibRaw `color.black` */
    uint32_t white_level; /* LibRaw `color.maximum` (sensor saturation) */
    uint32_t data_maximum;
    uint32_t flip;
    uint32_t dng_version; /* packed DNG spec version, 0 when not a DNG */
    uint32_t filters;     /* CFA bitmask, 0 for non-mosaic data */
    uint32_t raw_count;   /* number of RAW images in the file */
    uint32_t is_foveon;

    /* camera -> XYZ matrix as LibRaw reports it, kept for diagnostics and for future
     * camera-profile work. Latent's own conversion uses documented matrices instead of
     * trusting this, so a wrong entry here cannot silently tint images. */
    float cam_xyz[4][3];

    /* The camera's recorded white-balance multipliers (LibRaw `color.cam_mul`): the
     * per-channel gains that make the as-shot illuminant neutral. With cam_xyz they give
     * the as-shot illuminant's colour temperature, which is what lets a UI label the
     * relative v1 temperature slider in Kelvin (docs/decisions/0005). has_cam_mul is 0
     * when the file records no usable white balance. */
    float cam_mul[4];
    int32_t has_cam_mul;

    uint32_t thumb_width;
    uint32_t thumb_height;
    uint32_t thumb_format;
    uint32_t thumb_length;
} LatentRawInfo;

typedef struct LatentRawOptions {
    int32_t output_space;      /* LATENT_RAW_OUTPUT_* */
    int32_t demosaic_quality;  /* LibRaw user_qual: 0=linear, 1=VNG, 2=PPG, 3=AHD, 4=DCB, 11=DHT, 12=AAHD */
    int32_t half_size;         /* 1 = decode at half resolution */
    int32_t highlight_mode;    /* LibRaw -H: 0 clip, 1 unclip, 2 blend, 3..9 reconstruct */
    int32_t use_camera_wb;     /* 1 = apply the recorded white balance */
    int32_t no_auto_bright;    /* 1 = deterministic: sensor saturation maps to 1.0 */
    int32_t four_color_rgb;    /* 1 = do not interpolate the two greens together */
    int32_t user_flip;         /* -1 = honour the file, else 0..7 */
    float bright;              /* brightness multiplier, 1.0 = unchanged */
    int32_t dcb_iterations;    /* DCB refinement passes (0..10) */
    int32_t dcb_enhance;       /* 1 = DCB colour-enhancement pass */
    int32_t green_matching;    /* 1 = green-channel equilibration */
    int32_t use_camera_matrix; /* 0 = off, 1 = embed/camera matrix (default), 3 = force */
    int32_t _pad;              /* align pointer to 8 bytes */
    const char *camera_profile_path; /* optional ICC camera profile path or "embed", NULL = none */
} LatentRawOptions;

typedef struct LatentRawImage {
    uint32_t width;
    uint32_t height;
    uint32_t colors;
    uint32_t bits;      /* 8 or 16 for a decode; 8 for a bitmap thumbnail */
    uint32_t format;    /* LATENT_RAW_THUMB_* for thumbnails, 0 for a decode */
    uint32_t reserved;
    uint64_t data_size; /* bytes in `data` */
    void *data;         /* malloc'd by the shim; free with latent_raw_image_free */
} LatentRawImage;

typedef struct LatentRawDecodeReport {
    /* What LibRaw actually did, so a render can be described honestly instead of
     * claiming a pipeline it did not run. */
    int32_t output_space;
    int32_t demosaic_quality;
    int32_t half_size;
    int32_t bits;
    int32_t colors;
    int32_t used_camera_matrix;
    int32_t used_camera_wb;
    int32_t auto_bright_disabled;
    int32_t highlight_mode;
    int32_t used_camera_profile;
    float gamma_exponent;
    float gamma_slope;
    float bright;
    int32_t _pad;
    uint64_t pixels;
    uint64_t bytes;
} LatentRawDecodeReport;

/* --------------------------------------------------------------------------- */
/* Mosaic hook (highlight reconstruction spike)                                 */
/* --------------------------------------------------------------------------- */

/* Called once per decode with LibRaw's working mosaic after black subtraction and white
 * balance but before demosaicing. `image` is iwidth * iheight * 4 samples. When `shrunk`
 * is 0 only the site's own CFA channel is populated; when it is 1 (half-size decode) each
 * entry holds one whole Bayer quad. `saturation` is the value at which each channel's
 * sensor saturation lands after scaling. The callee must not throw or unwind. */
typedef void (*latent_raw_mosaic_hook)(void *ctx, uint16_t *image, uint32_t iwidth,
                                       uint32_t iheight, uint32_t filters, int32_t shrunk,
                                       const float *saturation);

class LatentLibRaw : public LibRaw {
public:
    LatentLibRaw() : LibRaw(LIBRAW_OPTIONS_NONE), hook(NULL), hook_ctx(NULL) {}
    latent_raw_mosaic_hook hook;
    void *hook_ctx;

    /* LibRaw's documented process-step callback; ctx is the LibRaw object itself. */
    static void on_scaled_mosaic(void *ctx) {
        LatentLibRaw *self = static_cast<LatentLibRaw *>(static_cast<LibRaw *>(ctx));
        libraw_data_t &d = self->imgdata;
        if (self->hook == NULL || d.image == NULL) return;
        float sat[4];
        for (int c = 0; c < 4; ++c) sat[c] = d.color.pre_mul[c] * 65535.0f;
        if (!(sat[3] > 0.0f)) sat[3] = sat[1];
        self->hook(self->hook_ctx, &d.image[0][0], d.sizes.iwidth, d.sizes.iheight,
                   d.idata.filters, d.sizes.iwidth != d.sizes.width ? 1 : 0, sat);
    }

    void arm() { callbacks.pre_preinterpolate_cb = hook ? &on_scaled_mosaic : NULL; }
};

/* --------------------------------------------------------------------------- */
/* Helpers                                                                      */
/* --------------------------------------------------------------------------- */

static void set_err(char *err, size_t err_len, const char *fmt, ...) {
    va_list ap;
    if (err == NULL || err_len == 0) return;
    va_start(ap, fmt);
    vsnprintf(err, err_len, fmt, ap);
    va_end(ap);
    err[err_len - 1] = '\0';
}

static void copy_str(char *dst, size_t dst_len, const char *src) {
    if (dst_len == 0) return;
    if (src == NULL) {
        dst[0] = '\0';
        return;
    }
    strncpy(dst, src, dst_len - 1);
    dst[dst_len - 1] = '\0';
}

/* Map a LibRaw return code onto a Latent status code.
 *
 * The distinction between "unsupported" and "malformed" is what lets the UI tell a
 * photographer "we cannot read this camera's format" apart from "this file is damaged"
 * (spec section 4). */
static int map_libraw_error(int rc) {
    switch (rc) {
    case LIBRAW_SUCCESS:
        return LATENT_RAW_OK;
    case LIBRAW_FILE_UNSUPPORTED:
        return LATENT_RAW_ERR_UNSUPPORTED;
    case LIBRAW_DATA_ERROR:
        return LATENT_RAW_ERR_MALFORMED;
    case LIBRAW_IO_ERROR:
    case LIBRAW_INPUT_CLOSED:
        return LATENT_RAW_ERR_IO;
    case LIBRAW_UNSUFFICIENT_MEMORY:
    case LIBRAW_MEMPOOL_OVERFLOW:
        return LATENT_RAW_ERR_MEMORY;
    case LIBRAW_NO_THUMBNAIL:
    case LIBRAW_UNSUPPORTED_THUMBNAIL:
    case LIBRAW_REQUEST_FOR_NONEXISTENT_THUMBNAIL:
        return LATENT_RAW_ERR_NO_THUMBNAIL;
    case LIBRAW_CANCELLED_BY_CALLBACK:
        return LATENT_RAW_ERR_CANCELLED;
    case LIBRAW_OUT_OF_ORDER_CALL:
    case LIBRAW_REQUEST_FOR_NONEXISTENT_IMAGE:
    case LIBRAW_NOT_IMPLEMENTED:
        return LATENT_RAW_ERR_STATE;
    default:
        if (LIBRAW_FATAL_ERROR(rc)) return LATENT_RAW_ERR_MALFORMED;
        return LATENT_RAW_ERR_ENGINE;
    }
}

/* Fill the error buffer from a LibRaw code, keeping the numeric code because it is the
 * only unambiguous way to report a decoder failure in a bug report. */
static int report_libraw(char *err, size_t err_len, const char *what, int rc) {
    const char *msg = LibRaw::strerror(rc);
    set_err(err, err_len, "%s failed with LibRaw code %d: %s", what, rc,
            (msg && *msg) ? msg : "no description available");
    return map_libraw_error(rc);
}

/* Copy LibRaw's `cdesc` colour-order string. See the struct comment: this is not the
 * Bayer layout. */
static void copy_cfa(char *dst, size_t dst_len, const libraw_data_t &d) {
    if (dst_len == 0) return;
    size_t n = 0;
    for (; n + 1 < dst_len && n < 4 && d.idata.cdesc[n] != '\0'; ++n) {
        dst[n] = d.idata.cdesc[n];
    }
    dst[n] = '\0';
}

static void fill_info(const libraw_data_t &d, LatentRawInfo *out) {
    std::memset(out, 0, sizeof(*out));

    copy_str(out->make, sizeof(out->make), d.idata.make);
    copy_str(out->model, sizeof(out->model), d.idata.model);
    copy_str(out->normalized_make, sizeof(out->normalized_make), d.idata.normalized_make);
    copy_str(out->normalized_model, sizeof(out->normalized_model), d.idata.normalized_model);
    copy_str(out->software, sizeof(out->software), d.idata.software);
    copy_str(out->lens, sizeof(out->lens), d.lens.makernotes.Lens);
    copy_str(out->decoder, sizeof(out->decoder), "");
    copy_cfa(out->colour_order, sizeof(out->colour_order), d);

    out->iso_speed = (float)d.other.iso_speed;
    out->shutter_seconds = (float)d.other.shutter;
    out->aperture = (float)d.other.aperture;
    out->focal_length_mm = (float)d.other.focal_len;
    out->timestamp_unix = (int64_t)d.other.timestamp;
    out->has_timestamp = d.other.timestamp > 0 ? 1 : 0;

    out->width = d.sizes.width;
    out->height = d.sizes.height;
    out->raw_width = d.sizes.raw_width;
    out->raw_height = d.sizes.raw_height;
    out->colors = (uint32_t)d.idata.colors;
    out->raw_bits = d.color.raw_bps;
    out->black_level = d.color.black;
    out->white_level = d.color.maximum;
    out->data_maximum = d.color.data_maximum;
    out->flip = (uint32_t)d.sizes.flip;
    out->dng_version = d.idata.dng_version;
    out->filters = d.idata.filters;
    out->raw_count = d.idata.raw_count;
    out->is_foveon = d.idata.is_foveon;

    for (int i = 0; i < 4; ++i)
        for (int j = 0; j < 3; ++j) out->cam_xyz[i][j] = (float)d.color.cam_xyz[i][j];

    out->has_cam_mul = d.color.cam_mul[0] > 0.0 && d.color.cam_mul[1] > 0.0 && d.color.cam_mul[2] > 0.0;
    for (int i = 0; i < 4; ++i) out->cam_mul[i] = (float)d.color.cam_mul[i];

    out->thumb_width = d.thumbnail.twidth;
    out->thumb_height = d.thumbnail.theight;
    out->thumb_format = (uint32_t)d.thumbnail.tformat;
    out->thumb_length = d.thumbnail.tlength;
}

/* Copy a libraw_processed_image_t into a LatentRawImage with a malloc'd buffer, so that
 * ownership of the pixels is entirely the shim's to define.
 *
 * `need_dims` separates the two payloads LibRaw can return:
 *   - a processed decode always carries its own width/height, so a zero there means the
 *     decoder produced nothing usable;
 *   - a JPEG thumbnail is passed through as an encoded stream and LibRaw deliberately
 *     leaves width/height at 0 because it has not decoded the JPEG. The dimensions are
 *     known from the container and are filled in by the caller. Rejecting that case as
 *     "corrupt" would discard every real camera preview, which is the bug this flag
 *     exists to prevent.
 */
static int adopt_image(libraw_processed_image_t *img, LatentRawImage *out, char *err,
                       size_t err_len, int need_dims) {
    void *buf;
    if (img == NULL) {
        set_err(err, err_len, "decoder returned no image");
        return LATENT_RAW_ERR_ENGINE;
    }
    if (img->data_size == 0 || (need_dims && (img->width == 0 || img->height == 0))) {
        libraw_dcraw_clear_mem(img);
        set_err(err, err_len,
                "decoder returned an empty image (%u x %u, %u bytes)", img->width,
                img->height, img->data_size);
        return LATENT_RAW_ERR_MALFORMED;
    }
    buf = std::malloc(img->data_size);
    if (buf == NULL) {
        libraw_dcraw_clear_mem(img);
        set_err(err, err_len, "out of memory allocating %u bytes for the decoded image",
                img->data_size);
        return LATENT_RAW_ERR_MEMORY;
    }
    std::memcpy(buf, img->data, img->data_size);

    std::memset(out, 0, sizeof(*out));
    out->width = img->width;
    out->height = img->height;
    out->colors = img->colors;
    out->bits = img->bits;
    out->data_size = img->data_size;
    out->data = buf;

    libraw_dcraw_clear_mem(img);
    return LATENT_RAW_OK;
}

/* --------------------------------------------------------------------------- */
/* Public C ABI                                                                 */
/* --------------------------------------------------------------------------- */

extern "C" {

/* Library identity, for diagnostics and for the third-party licence inventory. */
const char *latent_raw_libraw_version(void) { return LibRaw::version(); }

int32_t latent_raw_libraw_version_number(void) { return (int32_t)LibRaw::versionNumber(); }

int32_t latent_raw_camera_count(void) { return (int32_t)LibRaw::cameraCount(); }

/* NULL-terminated array of camera names the linked LibRaw build knows about. The
 * returned pointer is owned by LibRaw and must not be freed. */
const char *const *latent_raw_camera_list(void) { return LibRaw::cameraList(); }

/* Fill `out` with the defaults Latent uses. Rust owns the policy; this just guarantees
 * a well-formed struct even if the Rust side forgets a field. */
void latent_raw_options_default(LatentRawOptions *out) {
    if (out == NULL) return;
    std::memset(out, 0, sizeof(*out));
    out->output_space = LATENT_RAW_OUTPUT_PROPHOTO_LINEAR;
    out->demosaic_quality = 3; /* AHD */
    out->half_size = 0;
    out->highlight_mode = 0; /* clip; no invented highlight data */
    out->use_camera_wb = 1;
    out->no_auto_bright = 1;
    out->four_color_rgb = 0;
    out->user_flip = -1; /* honour the file's own orientation */
    out->bright = 1.0f;
    out->dcb_iterations = 2;
    out->dcb_enhance = 1;
    out->green_matching = 0;
    out->use_camera_matrix = 1;
    out->camera_profile_path = NULL;
}

/* Create a decoder session. Returns NULL with a message in `err` on failure. */
void *latent_raw_session_new(char *err, size_t err_len) {
    LibRaw *lr = NULL;
    try {
        lr = new LatentLibRaw();
    } catch (const std::bad_alloc &) {
        set_err(err, err_len, "out of memory allocating a LibRaw session");
        return NULL;
    } catch (const std::exception &e) {
        set_err(err, err_len, "LibRaw constructor threw: %s", e.what());
        return NULL;
    } catch (...) {
        set_err(err, err_len, "LibRaw constructor threw an unknown exception");
        return NULL;
    }
    return static_cast<void *>(lr);
}

/* Install (or, with NULL, remove) the mosaic hook used by the next decode. While one is
 * installed the decoder runs in its unclipped scaling mode and the hook owns highlights. */
void latent_raw_session_set_mosaic_hook(void *session, latent_raw_mosaic_hook hook, void *ctx) {
    if (session == NULL) return;
    LatentLibRaw *lr = static_cast<LatentLibRaw *>(static_cast<LibRaw *>(session));
    lr->hook = hook;
    lr->hook_ctx = ctx;
    lr->arm();
}

void latent_raw_session_destroy(void *session) {
    if (session == NULL) return;
    LibRaw *lr = static_cast<LibRaw *>(session);
    try {
        delete lr;
    } catch (...) {
        /* Nothing useful can be done, and an exception must not escape. */
    }
}

/* Identify the file (read its headers and metadata). Does not decompress pixel data, so
 * this is the cheap call used during import. */
int32_t latent_raw_session_identify(void *session, const char *path, char *err,
                                    size_t err_len) {
    if (session == NULL || path == NULL) {
        set_err(err, err_len, "null session or path");
        return LATENT_RAW_ERR_STATE;
    }
    LibRaw *lr = static_cast<LibRaw *>(session);
    try {
        int rc = lr->open_file(path);
        if (rc != LIBRAW_SUCCESS) return report_libraw(err, err_len, "identify", rc);
        return LATENT_RAW_OK;
    } catch (const std::exception &e) {
        set_err(err, err_len, "identify threw: %s", e.what());
        return LATENT_RAW_ERR_ENGINE;
    } catch (...) {
        set_err(err, err_len, "identify threw an unknown exception");
        return LATENT_RAW_ERR_ENGINE;
    }
}

/* Decompress the RAW pixel data. Required before decode or thumbnail extraction. */
int32_t latent_raw_session_unpack(void *session, char *err, size_t err_len) {
    if (session == NULL) {
        set_err(err, err_len, "null session");
        return LATENT_RAW_ERR_STATE;
    }
    LibRaw *lr = static_cast<LibRaw *>(session);
    try {
        int rc = lr->unpack();
        if (rc != LIBRAW_SUCCESS) return report_libraw(err, err_len, "unpack", rc);
        return LATENT_RAW_OK;
    } catch (const std::exception &e) {
        set_err(err, err_len, "unpack threw: %s", e.what());
        return LATENT_RAW_ERR_ENGINE;
    } catch (...) {
        set_err(err, err_len, "unpack threw an unknown exception");
        return LATENT_RAW_ERR_ENGINE;
    }
}

/* Extract the embedded preview without decompressing the RAW data.
 *
 * The result is *not* a Latent render. LatentRawImage::format says what the payload
 * actually is, and the caller is required to label it (spec section 6). */
int32_t latent_raw_session_unpack_thumb(void *session, char *err, size_t err_len) {
    if (session == NULL) {
        set_err(err, err_len, "null session");
        return LATENT_RAW_ERR_STATE;
    }
    LibRaw *lr = static_cast<LibRaw *>(session);
    try {
        int rc = lr->unpack_thumb();
        if (rc != LIBRAW_SUCCESS) return report_libraw(err, err_len, "unpack_thumb", rc);
        return LATENT_RAW_OK;
    } catch (const std::exception &e) {
        set_err(err, err_len, "unpack_thumb threw: %s", e.what());
        return LATENT_RAW_ERR_ENGINE;
    } catch (...) {
        set_err(err, err_len, "unpack_thumb threw an unknown exception");
        return LATENT_RAW_ERR_ENGINE;
    }
}

int32_t latent_raw_session_info(void *session, LatentRawInfo *out, char *err,
                                size_t err_len) {
    if (session == NULL || out == NULL) {
        set_err(err, err_len, "null session or output struct");
        return LATENT_RAW_ERR_STATE;
    }
    LibRaw *lr = static_cast<LibRaw *>(session);
    try {
        fill_info(lr->imgdata, out);
        /* The decoder routine name is only available after a query. */
        libraw_decoder_info_t di;
        std::memset(&di, 0, sizeof(di));
        if (lr->get_decoder_info(&di) == LIBRAW_SUCCESS && di.decoder_name != NULL) {
            copy_str(out->decoder, sizeof(out->decoder), di.decoder_name);
        }
        return LATENT_RAW_OK;
    } catch (const std::exception &e) {
        set_err(err, err_len, "info threw: %s", e.what());
        return LATENT_RAW_ERR_ENGINE;
    } catch (...) {
        set_err(err, err_len, "info threw an unknown exception");
        return LATENT_RAW_ERR_ENGINE;
    }
}

/* Demosaic and produce a processed image.
 *
 * With the Latent defaults this is linear 16-bit ProPhoto RGB: LibRaw has subtracted the
 * black level, applied the recorded white balance and the camera matrix, and run its own
 * demosaic; it has applied no gamma and no automatic brightening, so the numbers that
 * come out are proportional to scene light and fully determined by the file.
 */
int32_t latent_raw_session_decode(void *session, const LatentRawOptions *opts,
                                  LatentRawImage *out, LatentRawDecodeReport *report,
                                  char *err, size_t err_len) {
    if (session == NULL || out == NULL) {
        set_err(err, err_len, "null session or output struct");
        return LATENT_RAW_ERR_STATE;
    }
    LibRaw *lr = static_cast<LibRaw *>(session);
    LatentRawOptions o;
    latent_raw_options_default(&o);
    if (opts != NULL) o = *opts;

    try {
        libraw_output_params_t &p = lr->imgdata.params;

        p.output_color = o.output_space;
        p.output_bps = 16;
        p.gamm[0] = 1.0; /* linear: no gamma curve applied by the decoder */
        p.gamm[1] = 1.0;
        p.gamm[2] = p.gamm[3] = p.gamm[4] = p.gamm[5] = 0.0;
        p.no_auto_bright = o.no_auto_bright ? 1 : 0;
        p.use_camera_wb = o.use_camera_wb ? 1 : 0;
        p.use_auto_wb = 0;
        p.use_camera_matrix = o.use_camera_matrix;
        p.user_qual = o.demosaic_quality;
        p.highlight = static_cast<LatentLibRaw *>(lr)->hook != NULL ? 1 : o.highlight_mode;
        p.half_size = o.half_size ? 1 : 0;
        p.four_color_rgb = o.four_color_rgb ? 1 : 0;
        p.user_flip = o.user_flip;
        p.bright = o.bright;
        p.dcb_iterations = o.dcb_iterations;
        p.dcb_enhance_fl = o.dcb_enhance ? 1 : 0;
        p.green_matching = o.green_matching ? 1 : 0;
        p.med_passes = 0;
        p.threshold = 0.0;
        p.auto_bright_thr = 0.0;
        p.output_tiff = 0;
        p.output_profile = NULL;
        int used_cam_profile = 0;
        if (o.camera_profile_path != NULL && o.camera_profile_path[0] != '\0') {
            p.camera_profile = const_cast<char *>(o.camera_profile_path);
            used_cam_profile = 1;
        } else {
            p.camera_profile = NULL;
        }
        p.bad_pixels = NULL;
        p.dark_frame = NULL;

        int rc = lr->dcraw_process();
        p.camera_profile = NULL; /* never retain caller-owned pointer */
        if (rc != LIBRAW_SUCCESS) return report_libraw(err, err_len, "dcraw_process", rc);

        int mem_rc = LIBRAW_SUCCESS;
        libraw_processed_image_t *img = lr->dcraw_make_mem_image(&mem_rc);
        if (mem_rc != LIBRAW_SUCCESS)
            return report_libraw(err, err_len, "dcraw_make_mem_image", mem_rc);

        int adopted = adopt_image(img, out, err, err_len, 1);
        if (adopted != LATENT_RAW_OK) return adopted;
        out->format = 0; /* a decode, not a thumbnail */

        if (report != NULL) {
            std::memset(report, 0, sizeof(*report));
            report->output_space = p.output_color;
            report->demosaic_quality = p.user_qual;
            report->half_size = p.half_size;
            report->bits = (int32_t)out->bits;
            report->colors = (int32_t)out->colors;
            report->used_camera_matrix = p.use_camera_matrix;
            report->used_camera_wb = p.use_camera_wb;
            report->auto_bright_disabled = p.no_auto_bright;
            report->highlight_mode = p.highlight;
            report->used_camera_profile = used_cam_profile;
            report->gamma_exponent = (float)p.gamm[0];
            report->gamma_slope = (float)p.gamm[1];
            report->bright = p.bright;
            report->pixels = (uint64_t)out->width * (uint64_t)out->height;
            report->bytes = out->data_size;
        }
        return LATENT_RAW_OK;
    } catch (const std::exception &e) {
        set_err(err, err_len, "decode threw: %s", e.what());
        return LATENT_RAW_ERR_ENGINE;
    } catch (...) {
        set_err(err, err_len, "decode threw an unknown exception");
        return LATENT_RAW_ERR_ENGINE;
    }
}

/* Copy out the embedded preview. Requires latent_raw_session_unpack_thumb first. */
int32_t latent_raw_session_thumb(void *session, LatentRawImage *out, char *err,
                                 size_t err_len) {
    if (session == NULL || out == NULL) {
        set_err(err, err_len, "null session or output struct");
        return LATENT_RAW_ERR_STATE;
    }
    LibRaw *lr = static_cast<LibRaw *>(session);
    try {
        int mem_rc = LIBRAW_SUCCESS;
        libraw_processed_image_t *img = lr->dcraw_make_mem_thumb(&mem_rc);
        if (mem_rc != LIBRAW_SUCCESS)
            return report_libraw(err, err_len, "dcraw_make_mem_thumb", mem_rc);
        if (img == NULL) {
            set_err(err, err_len, "this file has no embedded preview");
            return LATENT_RAW_ERR_NO_THUMBNAIL;
        }
        /* Report what the payload actually is rather than assuming JPEG: LibRaw can
         * hand back H.265 or JPEG XL previews, and the caller must label them. */
        uint32_t fmt = (uint32_t)lr->imgdata.thumbnail.tformat;
        /* Thumbnails never require dimensions from the payload: an encoded JPEG stream
         * carries none, and LibRaw leaves width/height at 0 for it. A missing payload is
         * caught by the data_size check inside adopt_image. */
        int adopted = adopt_image(img, out, err, err_len, 0);
        if (adopted != LATENT_RAW_OK) return adopted;
        out->format = fmt;
        if (out->width == 0 || out->height == 0) {
            /* Fall back to what the container declared during identify. */
            out->width = lr->imgdata.thumbnail.twidth;
            out->height = lr->imgdata.thumbnail.theight;
        }
        return LATENT_RAW_OK;
    } catch (const std::exception &e) {
        set_err(err, err_len, "thumb threw: %s", e.what());
        return LATENT_RAW_ERR_ENGINE;
    } catch (...) {
        set_err(err, err_len, "thumb threw an unknown exception");
        return LATENT_RAW_ERR_ENGINE;
    }
}

void latent_raw_image_free(LatentRawImage *img) {
    if (img == NULL) return;
    if (img->data != NULL) {
        std::free(img->data);
        img->data = NULL;
    }
    img->data_size = 0;
}

/* Human-readable text for a Latent status code, so the Rust layer can build a message
 * even when the shim did not have room to write one. */
const char *latent_raw_status_text(int32_t code) {
    switch (code) {
    case LATENT_RAW_OK:
        return "ok";
    case LATENT_RAW_ERR_UNSUPPORTED:
        return "not a RAW or still-image format this decoder recognises";
    case LATENT_RAW_ERR_MALFORMED:
        return "image data is malformed, truncated or corrupt";
    case LATENT_RAW_ERR_IO:
        return "the file could not be read";
    case LATENT_RAW_ERR_MEMORY:
        return "out of memory";
    case LATENT_RAW_ERR_ENGINE:
        return "decoder failure";
    case LATENT_RAW_ERR_STATE:
        return "decoder called out of order";
    case LATENT_RAW_ERR_NO_THUMBNAIL:
        return "the file has no usable embedded preview";
    case LATENT_RAW_ERR_CANCELLED:
        return "decode was cancelled";
    default:
        return "unknown decoder status";
    }
}

} /* extern "C" */
