/* A flat interface to x265 for Rust, so Rust never depends on x265_param / x265_picture layouts.
 * The parameters are set the way FFmpeg's libavcodec/libx265.c sets them for an 8-bit
 * yuv420p input with no colour information (see x265.rs). */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "x265.h"

typedef struct cx265 {
    x265_encoder *enc;
    x265_param *p;
    x265_picture in;
    x265_picture out[2]; /* FFmpeg's FF_X265_MAX_LAYERS; one layer is used */
    int forced_idr;
} cx265;

static int is_keyframe(int t)
{
    switch (t) {
    case NAL_UNIT_CODED_SLICE_BLA_W_LP:
    case NAL_UNIT_CODED_SLICE_BLA_W_RADL:
    case NAL_UNIT_CODED_SLICE_BLA_N_LP:
    case NAL_UNIT_CODED_SLICE_IDR_W_RADL:
    case NAL_UNIT_CODED_SLICE_IDR_N_LP:
    case NAL_UNIT_CODED_SLICE_CRA:
        return 1;
    default:
        return 0;
    }
}

static int parse(cx265 *c, const char *k, const char *v, char *err, int errlen)
{
    int r = x265_param_parse(c->p, k, v);
    if (r == X265_PARAM_BAD_NAME) { snprintf(err, errlen, "x265 has no option %s", k); return -1; }
    if (r == X265_PARAM_BAD_VALUE) { snprintf(err, errlen, "x265 refused %s=%s", k, v); return -1; }
    return 0;
}

static void fail(cx265 *c)
{
    if (c->p) x265_param_free(c->p);
    free(c);
}

/* crf < 0: none; qp < 0: none; keyint < 0: x265's default (FFmpeg's -g -1). global_headers: the
 * stream goes into MP4/Matroska (AV_CODEC_FLAG_GLOBAL_HEADER), else headers repeat in it.
 * keys/vals: x265_param_parse pairs applied last, as FFmpeg applies -x265-params. */
cx265 *cx265_open(int width, int height, int fps_num, int fps_den, const char *preset, const char *tune, double crf, int qp, int keyint,
                  int global_headers, int forced_idr, const char *const *keys, const char *const *vals, int n, char *err, int errlen)
{
    char buf[64];
    cx265 *c = calloc(1, sizeof(*c));
    if (!c) return NULL;
    c->forced_idr = forced_idr;
    c->p = x265_param_alloc();
    if (!c->p) { snprintf(err, errlen, "x265: out of memory"); free(c); return NULL; }
    if (x265_param_default_preset(c->p, preset, tune) < 0) {
        snprintf(err, errlen, "unknown x265 preset %s / tune %s", preset ? preset : "-", tune ? tune : "-");
        fail(c);
        return NULL;
    }
    /* FFmpeg maps its own log level here; Captare passes log-level=error, and quiet is the default. */
    c->p->logLevel = X265_LOG_ERROR;
    c->p->frameNumThreads = 0; /* FFmpeg's automatic thread count */
    c->p->fpsNum = (uint32_t)fps_num;
    c->p->fpsDenom = (uint32_t)fps_den;
    c->p->sourceWidth = width;
    c->p->sourceHeight = height;
    c->p->bEnablePsnr = 0;
    c->p->bOpenGOP = 1; /* !AV_CODEC_FLAG_CLOSED_GOP */
    if (width < 64 || height < 64) c->p->maxCUSize = 32;
    if (width < 32 || height < 32) c->p->maxCUSize = 16;
    if (width < 16 || height < 16) {
        snprintf(err, errlen, "x265: picture too small (%dx%d)", width, height);
        fail(c);
        return NULL;
    }
    c->p->vui.bEnableVideoSignalTypePresentFlag = 1;
    c->p->vui.bEnableVideoFullRangeFlag = 0; /* yuv420p, range unspecified */
    c->p->vui.bEnableChromaLocInfoPresentFlag = 0;
    c->p->internalCsp = X265_CSP_I420;
    if (crf >= 0) {
        snprintf(buf, sizeof(buf), "%2.2f", crf);
        if (parse(c, "crf", buf, err, errlen) < 0) { fail(c); return NULL; }
    } else if (qp >= 0) {
        snprintf(buf, sizeof(buf), "%d", qp);
        if (parse(c, "qp", buf, err, errlen) < 0) { fail(c); return NULL; }
    }
    c->p->rc.vbvBufferSize = 0;
    c->p->rc.vbvMaxBitrate = 0;
    if (!global_headers) c->p->bRepeatHeaders = 1;
    if (keyint >= 0) {
        snprintf(buf, sizeof(buf), "%d", keyint);
        if (parse(c, "keyint", buf, err, errlen) < 0) { fail(c); return NULL; }
    }
    for (int i = 0; i < n; i++) {
        if (parse(c, keys[i], vals[i], err, errlen) < 0) { fail(c); return NULL; }
    }
    c->enc = x265_encoder_open(c->p);
    if (!c->enc) {
        snprintf(err, errlen, "x265 could not start an encoder for %dx%d", width, height);
        fail(c);
        return NULL;
    }
    x265_picture_init(c->p, &c->in);
    return c;
}

/* What x265_encoder_headers gives (VPS, SPS, PPS and the info SEI, Annex B), as FFmpeg's
 * extradata: into a malloc'd buffer. */
int cx265_headers(cx265 *c, uint8_t **out, int *len)
{
    x265_nal *nal;
    uint32_t nnal;
    int size = x265_encoder_headers(c->enc, &nal, &nnal);
    if (size <= 0 || nnal == 0) return -1;
    uint8_t *a = malloc(size);
    if (!a) return -1;
    memcpy(a, nal[0].payload, size); /* x265 keeps the payloads contiguous */
    *out = a;
    *len = size;
    return 0;
}

void cx265_free_buf(uint8_t *p) { free(p); }

/* Encode one I420 picture (planes NULL: flush). Returns the byte count at *out (Annex B,
 * valid until the next call), 0 when nothing came out, < 0 on error. */
int cx265_encode(cx265 *c, const uint8_t *const *planes, const int *strides, int64_t pts, int force_key, uint8_t **out, int64_t *opts,
                 int64_t *odts, int *key, int *slice_type)
{
    x265_nal *nal = NULL;
    uint32_t nnal = 0;
    x265_picture *pin = NULL;
    if (planes) {
        x265_picture_init(c->p, &c->in);
        for (int i = 0; i < 3; i++) { c->in.planes[i] = (void *)planes[i]; c->in.stride[i] = strides[i]; }
        c->in.pts = pts;
        c->in.bitDepth = 8;
        c->in.sliceType = force_key ? (c->forced_idr ? X265_TYPE_IDR : X265_TYPE_I) : X265_TYPE_AUTO;
        pin = &c->in;
    }
    memset(c->out, 0, sizeof(c->out));
    int r = x265_encoder_encode(c->enc, &nal, &nnal, pin, c->out);
    if (r < 0) return -1;
    if (!nnal) return 0;
    int size = 0, k = 0;
    for (uint32_t i = 0; i < nnal; i++) {
        size += nal[i].sizeBytes;
        if (is_keyframe(nal[i].type)) k = 1;
    }
    *out = nal[0].payload;
    *opts = c->out[0].pts;
    *odts = c->out[0].dts;
    *key = k;
    *slice_type = c->out[0].sliceType;
    return size;
}

/* The settings asked of x265 (0 threads: automatic), for the log. */
void cx265_describe(cx265 *c, char *buf, int len)
{
    snprintf(buf, len, "x265 %s %dx%d frame-threads=%d pools=%s bframes=%d keyint=%d open-gop=%d rc=%d crf=%.2f qp=%d ctu=%d", x265_version_str,
             c->p->sourceWidth, c->p->sourceHeight, c->p->frameNumThreads, c->p->numaPools && *c->p->numaPools ? c->p->numaPools : "auto", c->p->bframes,
             c->p->keyframeMax, c->p->bOpenGOP, c->p->rc.rateControlMode, c->p->rc.rfConstant, c->p->rc.qp, c->p->maxCUSize);
}

int cx265_bframes(cx265 *c) { return c->p->bframes; }

/* How many pictures come before it knows how much earlier than shown they are decoded
 * (Encoder::m_bframeDelay). */
int cx265_delay(cx265 *c)
{
    x265_param *p = x265_param_alloc();
    int n = 0;
    if (p) {
        x265_encoder_parameters(c->enc, p);
        n = p->bframes ? (p->bBPyramid ? 2 : 1) : 0;
        x265_param_free(p);
    }
    return n;
}

const char *cx265_version(void) { return x265_version_str; }

void cx265_close(cx265 *c)
{
    if (!c) return;
    if (c->enc) x265_encoder_close(c->enc);
    if (c->p) x265_param_free(c->p);
    free(c);
}
