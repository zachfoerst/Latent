/*
 * Latent <-> Little CMS 2 shim.
 *
 * lcms2's public API is plain C, but two things make direct Rust FFI awkward:
 *
 *   1. Pixel formats (TYPE_RGB_FLT, TYPE_RGB_16, ...) are preprocessor macros built
 *      out of other macros. Re-encoding them by hand in Rust would silently drift if
 *      lcms2 ever changed a bit position. Asking the real header for the value cannot.
 *   2. Building an ICC profile in memory takes several calls and allocations that all
 *      have to be paired correctly.
 *
 * So this file exposes a small, purpose-built C ABI over lcms2 and owns every lcms2
 * allocation. Latent's Rust code calls only the functions declared here.
 *
 * Input and output pixel formats are chosen *independently*. That is deliberate: a
 * 44 MP image as 32-bit float RGB is about 530 MB (spec section 6 calls this out), so
 * the display transform goes straight from float scene/display-linear to 8-bit encoded
 * output inside lcms2 instead of materialising a float intermediate.
 *
 * Thread safety: an lcms2 transform must not be used from two threads at once. This
 * shim does not add locking; `latent_color::cms::Transform` documents the constraint
 * and phase-1 rendering is serial.
 */

#include <lcms2.h>

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

/* ACEScg (AP1) chromaticities.
 *
 * AP1 primaries and the ACES white point, as published by the Academy's ACES
 * specification. The profile is *linear* (gamma 1.0) because ACEScg is a scene-linear
 * space; it is deliberately not a display profile and does not by itself produce a
 * finished photographic look (spec section 5).
 */
#define LATENT_AP1_WP_X 0.32168
#define LATENT_AP1_WP_Y 0.33767
/* AP1 primaries. These are NOT the AP0 primaries (0.7347/0.2653, 0/1, 0.0001/-0.0001):
 * AP0 is ACES2065-1, a wider interchange space. Using AP0 here would build a profile
 * that does not match the ACEScg data Latent actually puts through it. */
#define LATENT_AP1_R_X 0.71300
#define LATENT_AP1_R_Y 0.29300
#define LATENT_AP1_G_X 0.16500
#define LATENT_AP1_G_Y 0.83000
#define LATENT_AP1_B_X 0.12800
#define LATENT_AP1_B_Y 0.04400

/* Latent-specific intent codes, so the Rust side never needs lcms2's enum values. */
enum {
    LATENT_CMS_INTENT_RELATIVE = 0, /* relative colorimetric + black point compensation */
    LATENT_CMS_INTENT_PERCEPTUAL = 1,
    LATENT_CMS_INTENT_ABSOLUTE = 2
};

/* Latent-specific pixel format codes. */
enum {
    LATENT_CMS_PIXEL_U8 = 0,
    LATENT_CMS_PIXEL_U16 = 1,
    LATENT_CMS_PIXEL_F32 = 2
};

static void set_err(char *err, size_t err_len, const char *msg) {
    if (err == NULL || err_len == 0) return;
    strncpy(err, msg, err_len - 1);
    err[err_len - 1] = '\0';
}

static cmsUInt32Number pixel_format(int pixel) {
    switch (pixel) {
    case LATENT_CMS_PIXEL_U8:
        return TYPE_RGB_8;
    case LATENT_CMS_PIXEL_U16:
        return TYPE_RGB_16;
    case LATENT_CMS_PIXEL_F32:
        return TYPE_RGB_FLT;
    default:
        return 0;
    }
}

static cmsHPROFILE build_acescg_profile(void) {
    cmsCIExyY wp;
    cmsCIExyYTRIPLE prim;
    cmsToneCurve *linear;
    /* cmsCreateRGBProfile takes one transfer function *per channel*. Passing a pointer to
     * a single curve makes lcms2 read past the end of it, which is not a compiler error
     * (the types are compatible) but is undefined behaviour at runtime. All three
     * channels share the same curve; lcms2 duplicates them internally, so `linear` is
     * freed exactly once. */
    cmsToneCurve *trc[3];
    cmsHPROFILE prof;

    wp.x = LATENT_AP1_WP_X;
    wp.y = LATENT_AP1_WP_Y;
    wp.Y = 1.0;

    prim.Red.x = LATENT_AP1_R_X;
    prim.Red.y = LATENT_AP1_R_Y;
    prim.Red.Y = 1.0;
    prim.Green.x = LATENT_AP1_G_X;
    prim.Green.y = LATENT_AP1_G_Y;
    prim.Green.Y = 1.0;
    prim.Blue.x = LATENT_AP1_B_X;
    prim.Blue.y = LATENT_AP1_B_Y;
    prim.Blue.Y = 1.0;

    linear = cmsBuildGamma(NULL, 1.0);
    if (linear == NULL) return NULL;

    trc[0] = trc[1] = trc[2] = linear;
    prof = cmsCreateRGBProfile(&wp, &prim, trc);
    cmsFreeToneCurve(linear);
    return prof;
}

/* Build the display-referred working-space profile with a *tabulated* transfer function
 * supplied by the caller.
 *
 * A display-referred profile -- AP1 primaries and the ACES D60 white point, but with a
 * display transfer function instead of a linear one -- exists for speed, not for looks.
 * lcms2 evaluates 16-bit and float curves with per-sample floating-point maths (~70
 * ns/pixel measured on this Mac) but has a precomputed 8-bit path (~4 ns/pixel). Handing it
 * 8-bit values requires those values to be encoded with a transfer function that has enough
 * shadow precision, which is exactly what the sRGB curve provides. Latent therefore
 * tone-maps to display-linear, encodes with the sRGB OETF, and lets lcms2 decode through
 * this profile's TRC on its fast path. The colour maths -- primaries, white point
 * adaptation, destination TRC -- is still entirely lcms2's.
 *
 * The curve arrives as samples rather than as an lcms2 parametric sRGB curve because
 * lcms2's ICC serialisation downgraded the parametric form to a plain X^2.4 gamma when
 * measured through a round trip (mid-tones came back 13% dark). `curve16` holds `entries`
 * 16-bit values of the device->linear direction, shared by all three channels.
 */
void *latent_cms_acescg_display_referred_icc_from_curve(const uint16_t *curve16,
                                                        uint32_t entries, size_t *out_len,
                                                        char *err, size_t err_len) {
    cmsCIExyY wp;
    cmsCIExyYTRIPLE prim;
    cmsToneCurve *trc;
    cmsToneCurve *trcs[3];
    cmsHPROFILE prof;
    cmsUInt32Number needed = 0;
    void *buf;

    if (out_len != NULL) *out_len = 0;
    if (curve16 == NULL || entries < 2) {
        set_err(err, err_len, "a tabulated transfer function needs at least two entries");
        return NULL;
    }

    wp.x = LATENT_AP1_WP_X;
    wp.y = LATENT_AP1_WP_Y;
    wp.Y = 1.0;
    prim.Red.x = LATENT_AP1_R_X;
    prim.Red.y = LATENT_AP1_R_Y;
    prim.Red.Y = 1.0;
    prim.Green.x = LATENT_AP1_G_X;
    prim.Green.y = LATENT_AP1_G_Y;
    prim.Green.Y = 1.0;
    prim.Blue.x = LATENT_AP1_B_X;
    prim.Blue.y = LATENT_AP1_B_Y;
    prim.Blue.Y = 1.0;

    trc = cmsBuildTabulatedToneCurve16(NULL, entries, curve16);
    if (trc == NULL) {
        set_err(err, err_len, "lcms2 could not build the tabulated transfer function");
        return NULL;
    }
    trcs[0] = trcs[1] = trcs[2] = trc;
    prof = cmsCreateRGBProfile(&wp, &prim, trcs);
    cmsFreeToneCurve(trc);
    if (prof == NULL) {
        set_err(err, err_len,
                "lcms2 could not build the display-referred ACEScg (AP1 + tabulated sRGB) profile");
        return NULL;
    }
    if (!cmsSaveProfileToMem(prof, NULL, &needed) || needed == 0) {
        cmsCloseProfile(prof);
        set_err(err, err_len, "lcms2 could not size the display-referred working profile");
        return NULL;
    }
    buf = malloc(needed);
    if (buf == NULL) {
        cmsCloseProfile(prof);
        set_err(err, err_len, "out of memory sizing the display-referred working profile");
        return NULL;
    }
    if (!cmsSaveProfileToMem(prof, buf, &needed)) {
        free(buf);
        cmsCloseProfile(prof);
        set_err(err, err_len, "lcms2 could not serialise the display-referred working profile");
        return NULL;
    }
    cmsCloseProfile(prof);
    if (out_len != NULL) *out_len = (size_t)needed;
    return buf;
}

/* Version of the Little CMS headers this shim was compiled against, in lcms2's own
 * packed form (e.g. 2190 for 2.19). */
uint32_t latent_cms_version(void) { return (uint32_t)LCMS_VERSION; }

/* Build the working-space (linear ACEScg / AP1) ICC profile and hand back its bytes.
 *
 * Returns a malloc'd buffer and stores its length in *out_len, or NULL on failure.
 * Free with latent_cms_free(). Exposed because the working-space profile is worth
 * having as real bytes: it can be embedded in exports later and inspected in tests.
 */
void *latent_cms_acescg_icc(size_t *out_len, char *err, size_t err_len) {
    cmsHPROFILE prof = build_acescg_profile();
    cmsUInt32Number needed = 0;
    void *buf;

    if (out_len != NULL) *out_len = 0;
    if (prof == NULL) {
        set_err(err, err_len, "lcms2 could not build the ACEScg (linear AP1) profile");
        return NULL;
    }

    if (!cmsSaveProfileToMem(prof, NULL, &needed) || needed == 0) {
        cmsCloseProfile(prof);
        set_err(err, err_len, "lcms2 could not size the ACEScg profile");
        return NULL;
    }

    buf = malloc(needed);
    if (buf == NULL) {
        cmsCloseProfile(prof);
        set_err(err, err_len, "out of memory allocating the ACEScg profile buffer");
        return NULL;
    }

    if (!cmsSaveProfileToMem(prof, buf, &needed)) {
        free(buf);
        cmsCloseProfile(prof);
        set_err(err, err_len, "lcms2 could not serialise the ACEScg profile");
        return NULL;
    }

    cmsCloseProfile(prof);
    if (out_len != NULL) *out_len = (size_t)needed;
    return buf;
}

/* Bytes of lcms2's built-in sRGB profile, for embedding in exports.
 *
 * Exports are defined to carry their output profile (spec section 2), and sRGB is the
 * default. Free with latent_cms_free(). */
void *latent_cms_srgb_icc(size_t *out_len, char *err, size_t err_len) {
    cmsHPROFILE prof = cmsCreate_sRGBProfile();
    cmsUInt32Number needed = 0;
    void *buf;
    if (out_len != NULL) *out_len = 0;
    if (prof == NULL) {
        set_err(err, err_len, "lcms2 could not build its built-in sRGB profile");
        return NULL;
    }
    if (!cmsSaveProfileToMem(prof, NULL, &needed) || needed == 0) {
        cmsCloseProfile(prof);
        set_err(err, err_len, "lcms2 could not size the sRGB profile");
        return NULL;
    }
    buf = malloc(needed);
    if (buf == NULL) {
        cmsCloseProfile(prof);
        set_err(err, err_len, "out of memory sizing the sRGB profile buffer");
        return NULL;
    }
    if (!cmsSaveProfileToMem(prof, buf, &needed)) {
        free(buf);
        cmsCloseProfile(prof);
        set_err(err, err_len, "lcms2 could not serialise the sRGB profile");
        return NULL;
    }
    cmsCloseProfile(prof);
    if (out_len != NULL) *out_len = (size_t)needed;
    return buf;
}

/* Validate that `icc` is a readable RGB ICC profile usable as a display/output target.
 * Returns 1 if valid, 0 if invalid (writing a human-readable reason into `err`). */
int latent_cms_validate_rgb_profile(const void *icc, size_t icc_len, char *err, size_t err_len) {
    cmsHPROFILE prof;
    cmsColorSpaceSignature cs;
    set_err(err, err_len, "");
    if (icc == NULL || icc_len < 128) {
        set_err(err, err_len, "ICC profile is shorter than the 128-byte ICC header");
        return 0;
    }
    prof = cmsOpenProfileFromMem(icc, (cmsUInt32Number)icc_len);
    if (prof == NULL) {
        set_err(err, err_len, "ICC profile could not be opened by Little CMS");
        return 0;
    }
    cs = cmsGetColorSpace(prof);
    cmsCloseProfile(prof);
    if (cs != cmsSigRgbData) {
        set_err(err, err_len, "ICC profile is not an RGB colour space");
        return 0;
    }
    return 1;
}

static void set_profile_description(cmsHPROFILE prof, const char *desc) {
    cmsMLU *mlu = cmsMLUalloc(NULL, 1);
    if (mlu == NULL) return;
    cmsMLUsetASCII(mlu, "en", "US", desc);
    cmsWriteTag(prof, cmsSigProfileDescriptionTag, mlu);
    cmsMLUfree(mlu);
}

static void *serialise_profile(cmsHPROFILE prof, size_t *out_len, const char *label,
                               char *err, size_t err_len) {
    cmsUInt32Number needed = 0;
    void *buf;
    if (out_len != NULL) *out_len = 0;
    if (prof == NULL) {
        set_err(err, err_len, label);
        return NULL;
    }
    if (!cmsSaveProfileToMem(prof, NULL, &needed) || needed == 0) {
        cmsCloseProfile(prof);
        set_err(err, err_len, "lcms2 could not size the RGB profile");
        return NULL;
    }
    buf = malloc(needed);
    if (buf == NULL) {
        cmsCloseProfile(prof);
        set_err(err, err_len, "out of memory sizing the RGB profile buffer");
        return NULL;
    }
    if (!cmsSaveProfileToMem(prof, buf, &needed)) {
        free(buf);
        cmsCloseProfile(prof);
        set_err(err, err_len, "lcms2 could not serialise the RGB profile");
        return NULL;
    }
    cmsCloseProfile(prof);
    if (out_len != NULL) *out_len = (size_t)needed;
    return buf;
}

/* Build a standard Display P3 ICC profile (D65, P3 primaries, tabulated sRGB TRC). */
void *latent_cms_display_p3_icc_from_curve(const uint16_t *curve16, uint32_t entries,
                                           size_t *out_len, char *err, size_t err_len) {
    cmsCIExyY wp = {0.3127, 0.3290, 1.0};
    cmsCIExyYTRIPLE prim = {
        {0.6800, 0.3200, 1.0},
        {0.2650, 0.6900, 1.0},
        {0.1500, 0.0600, 1.0},
    };
    cmsToneCurve *trc;
    cmsToneCurve *trcs[3];
    cmsHPROFILE prof;

    if (out_len != NULL) *out_len = 0;
    if (curve16 == NULL || entries < 2) {
        set_err(err, err_len, "Display P3 transfer curve needs at least two entries");
        return NULL;
    }
    trc = cmsBuildTabulatedToneCurve16(NULL, entries, curve16);
    if (trc == NULL) {
        set_err(err, err_len, "lcms2 could not build the Display P3 transfer curve");
        return NULL;
    }
    trcs[0] = trcs[1] = trcs[2] = trc;
    prof = cmsCreateRGBProfile(&wp, &prim, trcs);
    cmsFreeToneCurve(trc);
    if (prof != NULL) set_profile_description(prof, "Display P3");
    return serialise_profile(prof, out_len, "lcms2 could not build the Display P3 profile", err,
                             err_len);
}

/* Build a standard Adobe RGB (1998) ICC profile (D65, Adobe RGB primaries, gamma 563/256). */
void *latent_cms_adobe_rgb_icc(size_t *out_len, char *err, size_t err_len) {
    cmsCIExyY wp = {0.3127, 0.3290, 1.0};
    cmsCIExyYTRIPLE prim = {
        {0.6400, 0.3300, 1.0},
        {0.2100, 0.7100, 1.0},
        {0.1500, 0.0600, 1.0},
    };
    cmsToneCurve *trc = cmsBuildGamma(NULL, 563.0 / 256.0);
    cmsToneCurve *trcs[3];
    cmsHPROFILE prof;

    if (out_len != NULL) *out_len = 0;
    if (trc == NULL) {
        set_err(err, err_len, "lcms2 could not build the Adobe RGB gamma curve");
        return NULL;
    }
    trcs[0] = trcs[1] = trcs[2] = trc;
    prof = cmsCreateRGBProfile(&wp, &prim, trcs);
    cmsFreeToneCurve(trc);
    if (prof != NULL) set_profile_description(prof, "Adobe RGB (1998)");
    return serialise_profile(prof, out_len, "lcms2 could not build the Adobe RGB profile", err,
                             err_len);
}

/* Build a standard ProPhoto RGB (ROMM) ICC profile (D50, ProPhoto primaries, gamma 1.8). */
void *latent_cms_prophoto_rgb_icc(size_t *out_len, char *err, size_t err_len) {
    cmsCIExyY wp = {0.3457, 0.3585, 1.0};
    cmsCIExyYTRIPLE prim = {
        {0.7347, 0.2653, 1.0},
        {0.1596, 0.8404, 1.0},
        {0.0366, 0.0001, 1.0},
    };
    cmsToneCurve *trc = cmsBuildGamma(NULL, 1.8);
    cmsToneCurve *trcs[3];
    cmsHPROFILE prof;

    if (out_len != NULL) *out_len = 0;
    if (trc == NULL) {
        set_err(err, err_len, "lcms2 could not build the ProPhoto RGB gamma curve");
        return NULL;
    }
    trcs[0] = trcs[1] = trcs[2] = trc;
    prof = cmsCreateRGBProfile(&wp, &prim, trcs);
    cmsFreeToneCurve(trc);
    if (prof != NULL) set_profile_description(prof, "ProPhoto RGB");
    return serialise_profile(prof, out_len, "lcms2 could not build the ProPhoto RGB profile", err,
                             err_len);
}

/* Human-readable description of an ICC profile, for diagnostics and the UI status bar.
 *
 * Writes a NUL-terminated UTF-8 string into `buf`. Returns the number of characters
 * written excluding the terminator, or 0 if the profile could not be read.
 */
size_t latent_cms_profile_description(const void *icc, size_t icc_len, char *buf, size_t buf_len) {
    cmsHPROFILE prof;
    cmsUInt32Number got;

    if (buf != NULL && buf_len > 0) buf[0] = '\0';
    if (icc == NULL || icc_len == 0 || buf == NULL || buf_len == 0) return 0;

    prof = cmsOpenProfileFromMem(icc, (cmsUInt32Number)icc_len);
    if (prof == NULL) return 0;

    got = cmsGetProfileInfoUTF8(prof, cmsInfoDescription, "en", "US", buf, (cmsUInt32Number)buf_len);
    cmsCloseProfile(prof);

    if (got == 0) {
        buf[0] = '\0';
        return 0;
    }
    if (got > 0 && buf[got - 1] == '\0') return (size_t)got - 1;
    return (size_t)got;
}

/* Create a transform.
 *
 *   src_icc   NULL means "the built-in linear ACEScg (AP1, D60) working space".
 *   dst_icc   NULL means "the lcms2 built-in sRGB profile". Callers must treat that as
 *             a labelled fallback, not as a detected display profile.
 *   intent    one of LATENT_CMS_INTENT_*.
 *   src_pixel / dst_pixel   one of LATENT_CMS_PIXEL_*; these may differ.
 *
 * Returns an opaque handle, or NULL with a message in `err`.
 * Destroy with latent_cms_transform_destroy().
 */
void *latent_cms_transform_new(const void *src_icc, size_t src_len, const void *dst_icc,
                               size_t dst_len, int intent, int src_pixel, int dst_pixel,
                               char *err, size_t err_len) {
    cmsHPROFILE src = NULL;
    cmsHPROFILE dst = NULL;
    cmsHTRANSFORM xform;
    cmsUInt32Number src_format;
    cmsUInt32Number dst_format;
    cmsUInt32Number flags;
    cmsUInt32Number cms_intent;

    set_err(err, err_len, "");

    src_format = pixel_format(src_pixel);
    dst_format = pixel_format(dst_pixel);
    if (src_format == 0 || dst_format == 0) {
        set_err(err, err_len, "unknown pixel format");
        return NULL;
    }

    switch (intent) {
    case LATENT_CMS_INTENT_RELATIVE:
        cms_intent = INTENT_RELATIVE_COLORIMETRIC;
        /* No black point compensation here, deliberately. In lcms2 BPC forces the
         * transform onto a CLUT path, which measured roughly 6x slower per pixel on real
         * photographs (3.1 s vs 0.5 s for a 44 MP frame) while changing nothing: both ends
         * of this transform have a black point of zero, so there is no black to compensate.
         * The pixel-equivalence of dropping it is asserted in tests against real renders. */
        flags = 0;
        break;
    case LATENT_CMS_INTENT_PERCEPTUAL:
        cms_intent = INTENT_PERCEPTUAL;
        flags = 0;
        break;
    case LATENT_CMS_INTENT_ABSOLUTE:
        /* Black point compensation would defeat the point of absolute colorimetric. */
        cms_intent = INTENT_ABSOLUTE_COLORIMETRIC;
        flags = 0;
        break;
    default:
        set_err(err, err_len, "unknown render intent");
        return NULL;
    }

    if (src_icc != NULL && src_len > 0) {
        src = cmsOpenProfileFromMem(src_icc, (cmsUInt32Number)src_len);
        if (src == NULL) {
            set_err(err, err_len, "source ICC profile is not readable by lcms2");
            return NULL;
        }
    } else {
        src = build_acescg_profile();
        if (src == NULL) {
            set_err(err, err_len, "could not build the built-in ACEScg source profile");
            return NULL;
        }
    }

    if (dst_icc != NULL && dst_len > 0) {
        dst = cmsOpenProfileFromMem(dst_icc, (cmsUInt32Number)dst_len);
        if (dst == NULL) {
            cmsCloseProfile(src);
            set_err(err, err_len, "destination ICC profile is not readable by lcms2");
            return NULL;
        }
    } else {
        dst = cmsCreate_sRGBProfile();
        if (dst == NULL) {
            cmsCloseProfile(src);
            set_err(err, err_len, "could not build the built-in sRGB destination profile");
            return NULL;
        }
    }

    xform = cmsCreateTransform(src, src_format, dst, dst_format, cms_intent, flags);
    cmsCloseProfile(src);
    cmsCloseProfile(dst);

    if (xform == NULL) {
        set_err(err, err_len, "lcms2 could not build a transform between these profiles");
        return NULL;
    }
    return xform;
}

/* Apply a transform to `pixels` RGB triples.
 *
 * `in` and `out` are interpreted according to the formats the transform was created
 * with, so each must hold `pixels * 3` samples of the right size. lcms2 does not read
 * `out`, so the buffers must not overlap.
 */
void latent_cms_transform_apply(void *xform, const void *in, void *out, uint32_t pixels) {
    if (xform == NULL || in == NULL || out == NULL || pixels == 0) return;
    cmsDoTransform((cmsHTRANSFORM)xform, in, out, (cmsUInt32Number)pixels);
}

void latent_cms_transform_destroy(void *xform) {
    if (xform != NULL) cmsDeleteTransform((cmsHTRANSFORM)xform);
}

void latent_cms_free(void *p) { free(p); }
