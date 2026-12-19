/* A flat interface to libwebp's WebPAnimEncoder for Rust, so Rust never depends on WebPConfig,
 * WebPPicture or WebPAnimEncoderOptions layouts. Set up the way FFmpeg's
 * libavcodec/libwebpenc_common.c + libwebpenc_animencoder.c set it up (see webp.rs). */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "webp/encode.h"
#include "webp/mux.h"

typedef struct cwebp_anim {
    WebPAnimEncoder *enc;
    WebPConfig config;
    int width, height;
} cwebp_anim;

/* ff_libwebp_encode_init_common() with preset none (-1): WebPConfigInit, then lossless,
 * quality and method (compression_level) and WebPValidateConfig; then
 * libwebp_anim_encode_init(): WebPAnimEncoderOptionsInit defaults (verbose off). */
cwebp_anim *cwebp_anim_open(int width, int height, float quality, int lossless, int method, char *err, int errlen)
{
    WebPAnimEncoderOptions opts;
    cwebp_anim *c;
    if (width > WEBP_MAX_DIMENSION || height > WEBP_MAX_DIMENSION) {
        snprintf(err, errlen, "Picture size is too large. Max is %dx%d.", WEBP_MAX_DIMENSION, WEBP_MAX_DIMENSION);
        return NULL;
    }
    c = calloc(1, sizeof(*c));
    if (!c) return NULL;
    if (!WebPConfigInit(&c->config)) {
        snprintf(err, errlen, "WebPConfigInit failed (libwebp version mismatch)");
        free(c);
        return NULL;
    }
    c->config.lossless = lossless;
    c->config.quality = quality;
    c->config.method = method;
    if (!WebPValidateConfig(&c->config)) {
        snprintf(err, errlen, "invalid WebP configuration (quality %.2f, method %d)", quality, method);
        free(c);
        return NULL;
    }
    memset(&opts, 0, sizeof(opts));
    if (!WebPAnimEncoderOptionsInit(&opts)) {
        snprintf(err, errlen, "WebPAnimEncoderOptionsInit failed (libwebp version mismatch)");
        free(c);
        return NULL;
    }
    opts.verbose = 0;
    c->enc = WebPAnimEncoderNew(width, height, &opts);
    if (!c->enc) {
        snprintf(err, errlen, "WebPAnimEncoderNew failed for %dx%d", width, height);
        free(c);
        return NULL;
    }
    c->width = width;
    c->height = height;
    return c;
}

/* ff_libwebp_get_frame() for AV_PIX_FMT_RGB32 (BGRA bytes in memory): use_argb with the
 * frame's own pixels; then WebPAnimEncoderAdd (which copies the picture). Returns 0 on
 * success, else the WebPEncodingError (or -1). */
int cwebp_anim_add(cwebp_anim *c, const uint8_t *bgra, int stride, int timestamp_ms)
{
    WebPPicture pic;
    int ok, code;
    if (!WebPPictureInit(&pic)) return -1;
    pic.width = c->width;
    pic.height = c->height;
    pic.use_argb = 1;
    pic.argb = (uint32_t *)bgra;
    pic.argb_stride = stride / 4;
    ok = WebPAnimEncoderAdd(c->enc, &pic, timestamp_ms, &c->config);
    code = ok ? 0 : (pic.error_code ? (int)pic.error_code : -1);
    WebPPictureFree(&pic); /* owns nothing: frees no pixels */
    return code;
}

/* ff_libwebp_get_frame() for AV_PIX_FMT_YUV420P / YUVA420P (alpha NULL: plain 4:2:0):
 * use_argb 0 with the frame's planes, colorspace WEBP_YUV420 / WEBP_YUV420A; then
 * WebPAnimEncoderAdd. Returns as cwebp_anim_add. */
int cwebp_anim_add_yuv(cwebp_anim *c, const uint8_t *y, const uint8_t *u, const uint8_t *v, const uint8_t *a,
                       int y_stride, int uv_stride, int a_stride, int timestamp_ms)
{
    WebPPicture pic;
    int ok, code;
    if (!WebPPictureInit(&pic)) return -1;
    pic.width = c->width;
    pic.height = c->height;
    pic.use_argb = 0;
    pic.y = (uint8_t *)y;
    pic.u = (uint8_t *)u;
    pic.v = (uint8_t *)v;
    pic.y_stride = y_stride;
    pic.uv_stride = uv_stride;
    if (a) {
        pic.colorspace = WEBP_YUV420A;
        pic.a = (uint8_t *)a;
        pic.a_stride = a_stride;
    } else {
        pic.colorspace = WEBP_YUV420;
    }
    ok = WebPAnimEncoderAdd(c->enc, &pic, timestamp_ms, &c->config);
    code = ok ? 0 : (pic.error_code ? (int)pic.error_code : -1);
    WebPPictureFree(&pic); /* owns nothing */
    return code;
}

/* A last WebPAnimEncoderAdd(NULL, timestamp) that ends the last frame at that time (FFmpeg
 * does not call it). */
int cwebp_anim_end(cwebp_anim *c, int timestamp_ms)
{
    return WebPAnimEncoderAdd(c->enc, NULL, timestamp_ms, NULL) ? 0 : -1;
}

/* WebPAnimEncoderAssemble: the whole file into *out (free with cwebp_free). */
int cwebp_anim_assemble(cwebp_anim *c, uint8_t **out, size_t *len)
{
    WebPData data;
    WebPDataInit(&data);
    if (!WebPAnimEncoderAssemble(c->enc, &data)) {
        WebPDataClear(&data);
        return -1;
    }
    *out = (uint8_t *)data.bytes;
    *len = data.size;
    return 0;
}

const char *cwebp_anim_error(cwebp_anim *c)
{
    return WebPAnimEncoderGetError(c->enc);
}

void cwebp_free(uint8_t *p)
{
    WebPFree(p);
}

void cwebp_anim_close(cwebp_anim *c)
{
    if (!c) return;
    if (c->enc) WebPAnimEncoderDelete(c->enc);
    free(c);
}
