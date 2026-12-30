/* A flat interface to libvpx's VP9 encoder and its VP8 and VP9 decoders for Rust, so Rust never depends on
 * vpx_codec_enc_cfg_t / vpx_image_t layouts. The encoder is set up the way FFmpeg's
 * libavcodec/libvpxenc.c sets up `-c:v libvpx-vp9` (see vpx.rs), the decoder like
 * libavcodec/libvpxdec.c. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "vpx/vpx_encoder.h"
#include "vpx/vpx_decoder.h"
#include "vpx/vp8cx.h"
#include "vpx/vp8dx.h"
#include "vpx_config.h"
#include "picture.h"

/* libvpxenc.c / libvpxdec.c: MAX_VPX_THREADS */
#define MAX_VPX_THREADS 64

typedef struct cvpx_enc {
    vpx_codec_ctx_t ctx;
    vpx_image_t img;
    unsigned long deadline;
    vpx_codec_iter_t iter;
    int open;
} cvpx_enc;

static void enc_err(vpx_codec_ctx_t *ctx, const char *what, char *err, int errlen)
{
    const char *detail = vpx_codec_error_detail(ctx);
    snprintf(err, errlen, "libvpx: %s: %s%s%s", what, vpx_codec_error(ctx), detail ? " - " : "", detail ? detail : "");
}

/* Controls are only warnings in libvpxenc.c (codecctl_int); a failure is reported in warn. */
static void ctl(cvpx_enc *c, int id, int val, char *warn, int warnlen)
{
    if (vpx_codec_control_(&c->ctx, id, val) != VPX_CODEC_OK && warn && !warn[0])
        snprintf(warn, warnlen, "libvpx refused control %d = %d: %s", id, val, vpx_codec_error(&c->ctx));
}

/* keyint < 0: FFmpeg's default (-g not given: libvpx's own kf_max_dist). row_mt < 0: not set. */
cvpx_enc *cvpx_enc_open(int width, int height, int tb_num, int tb_den, int threads, int crf, int realtime, int cpu_used, int row_mt,
                        int keyint, char *err, int errlen, char *warn, int warnlen)
{
    vpx_codec_enc_cfg_t cfg;
    vpx_codec_err_t res;
    cvpx_enc *c = calloc(1, sizeof(*c));
    if (!c) return NULL;
    if ((res = vpx_codec_enc_config_default(vpx_codec_vp9_cx(), &cfg, 0)) != VPX_CODEC_OK) {
        snprintf(err, errlen, "libvpx: failed to get config: %s", vpx_codec_err_to_string(res));
        free(c);
        return NULL;
    }
    /* set_pix_fmt: yuv420p */
    cfg.g_bit_depth = cfg.g_input_bit_depth = 8;
    cfg.g_profile = 0;
    cfg.g_w = width;
    cfg.g_h = height;
    cfg.g_timebase.num = tb_num;
    cfg.g_timebase.den = tb_den;
    cfg.g_threads = threads < MAX_VPX_THREADS ? threads : MAX_VPX_THREADS;
    /* lag-in-frames shares its field with the legacy rc_lookahead option, whose default (25)
     * is the one av_opt_set_defaults leaves in place. */
    cfg.g_lag_in_frames = 25;
    cfg.g_pass = VPX_RC_ONE_PASS;
    /* -b:v 0 with -crf: constant quality (VPX_Q); rc_target_bitrate stays libvpx's. */
    cfg.rc_end_usage = VPX_Q;
    /* qmin / qmax default to -1: libvpx's 0..63 stay. */
    if (crf < (int)cfg.rc_min_quantizer || crf > (int)cfg.rc_max_quantizer) {
        snprintf(err, errlen, "libvpx: CQ level %d must be between minimum and maximum quantizer value (%u-%u)", crf, cfg.rc_min_quantizer,
                 cfg.rc_max_quantizer);
        free(c);
        return NULL;
    }
    cfg.rc_dropframe_thresh = 0;                      /* drop-threshold default */
    cfg.rc_2pass_vbr_bias_pct = 50;                   /* lrint(qcompress 0.5 * 100) */
    cfg.rc_buf_optimal_sz = cfg.rc_buf_sz * 5 / 6;
    if (keyint >= 0) cfg.kf_max_dist = keyint;        /* -g */
    cfg.g_error_resilient = 0;
    res = vpx_codec_enc_init(&c->ctx, vpx_codec_vp9_cx(), &cfg, 0);
    if (res != VPX_CODEC_OK) {
        enc_err(&c->ctx, "failed to initialize encoder", err, errlen);
        free(c);
        return NULL;
    }
    c->open = 1;
    if (warn && warnlen) warn[0] = 0;
    ctl(c, VP8E_SET_CPUUSED, cpu_used, warn, warnlen);
    /* auto-alt-ref: -1, not set. The arnr options also share fields with legacy options whose
     * defaults win: arnr_max_frames 0, arnr_strength 3, arnr_type 3. */
    ctl(c, VP8E_SET_ARNR_MAXFRAMES, 0, warn, warnlen);
    ctl(c, VP8E_SET_ARNR_STRENGTH, 3, warn, warnlen);
    ctl(c, VP8E_SET_ARNR_TYPE, 3, warn, warnlen);
    ctl(c, VP8E_SET_STATIC_THRESHOLD, 0, warn, warnlen);
    ctl(c, VP8E_SET_CQ_LEVEL, crf, warn, warnlen);
    /* set_colorspace: unspecified -> VPX_CS_UNKNOWN; set_color_range: unspecified -> studio */
    ctl(c, VP9E_SET_COLOR_SPACE, VPX_CS_UNKNOWN, warn, warnlen);
    ctl(c, VP9E_SET_COLOR_RANGE, VPX_CR_STUDIO_RANGE, warn, warnlen);
    ctl(c, VP9E_SET_TARGET_LEVEL, 255, warn, warnlen);
    if (row_mt >= 0) ctl(c, VP9E_SET_ROW_MT, row_mt, warn, warnlen);
    c->deadline = realtime ? VPX_DL_REALTIME : VPX_DL_GOOD_QUALITY;
    /* dummy pointer, replaced on every encode */
    vpx_img_wrap(&c->img, VPX_IMG_FMT_I420, width, height, 1, (unsigned char *)1);
    c->img.bit_depth = 8;
    return c;
}

/* libvpxenc.c set_colorspace / set_color_range (cs: a vpx_color_space, range: a vpx_color_range)
 * and the per-frame rawimg->range. Before the first picture. */
void cvpx_enc_colour(cvpx_enc *c, int cs, int range, char *warn, int warnlen)
{
    if (warn && warnlen) warn[0] = 0;
    if (cs >= 0) ctl(c, VP9E_SET_COLOR_SPACE, cs, warn, warnlen);
    ctl(c, VP9E_SET_COLOR_RANGE, range, warn, warnlen);
    c->img.range = (vpx_color_range_t)range;
}

/* Encode one picture (planes NULL: flush). Then fetch the packets with cvpx_enc_next. */
int cvpx_enc_encode(cvpx_enc *c, const uint8_t *const *planes, const int *strides, int64_t pts, unsigned long duration, int force_key,
                    char *err, int errlen)
{
    vpx_image_t *img = NULL;
    if (planes) {
        for (int i = 0; i < 3; i++) {
            c->img.planes[i] = (unsigned char *)planes[i];
            c->img.stride[i] = strides[i];
        }
        img = &c->img;
    }
    c->iter = NULL;
    if (vpx_codec_encode(&c->ctx, img, pts, duration, force_key ? VPX_EFLAG_FORCE_KF : 0, c->deadline) != VPX_CODEC_OK) {
        enc_err(&c->ctx, "error encoding frame", err, errlen);
        return -1;
    }
    return 0;
}

/* The next frame packet from the last encode: 1 with the packet (valid until the next encoder
 * call), 0 when there are no more. Other packet kinds are skipped, as libvpxenc.c does
 * without -flags +psnr or two-pass. */
int cvpx_enc_next(cvpx_enc *c, const uint8_t **data, size_t *size, int64_t *pts, int *key, int *invisible)
{
    const vpx_codec_cx_pkt_t *pkt;
    while ((pkt = vpx_codec_get_cx_data(&c->ctx, &c->iter))) {
        if (pkt->kind != VPX_CODEC_CX_FRAME_PKT) continue;
        *data = pkt->data.frame.buf;
        *size = pkt->data.frame.sz;
        *pts = pkt->data.frame.pts;
        *key = !!(pkt->data.frame.flags & VPX_FRAME_IS_KEY);
        *invisible = !!(pkt->data.frame.flags & VPX_FRAME_IS_INVISIBLE);
        return 1;
    }
    return 0;
}

void cvpx_enc_close(cvpx_enc *c)
{
    if (!c) return;
    if (c->open) vpx_codec_destroy(&c->ctx);
    free(c);
}

typedef struct cvpx_dec {
    vpx_codec_ctx_t ctx;
    vpx_codec_iter_t iter;
    int vp8;
} cvpx_dec;

cvpx_dec *cvpx_dec_open(int vp8, int threads, char *err, int errlen)
{
    vpx_codec_dec_cfg_t cfg = { 0 };
    cvpx_dec *c = calloc(1, sizeof(*c));
    if (!c) return NULL;
    cfg.threads = threads < MAX_VPX_THREADS ? threads : MAX_VPX_THREADS;
    if (vpx_codec_dec_init(&c->ctx, vp8 ? vpx_codec_vp8_dx() : vpx_codec_vp9_dx(), &cfg, 0) != VPX_CODEC_OK) {
        snprintf(err, errlen, "libvpx: failed to initialize decoder: %s", vpx_codec_error(&c->ctx));
        free(c);
        return NULL;
    }
    c->vp8 = vp8;
    return c;
}

/* Decode one packet (data NULL: flush). Then fetch the pictures with cvpx_dec_next. */
int cvpx_dec_decode(cvpx_dec *c, const uint8_t *data, size_t size, char *err, int errlen)
{
    c->iter = NULL;
#if DECODE_WIDTH_LIMIT < 16384
    /* Fuzz tests: VP8 has no limit of its own. */
    vpx_codec_stream_info_t si = { sizeof(si) };
    if (c->vp8 && data && vpx_codec_peek_stream_info(vpx_codec_vp8_dx(), data, (unsigned int)size, &si) == VPX_CODEC_OK && (si.w > DECODE_WIDTH_LIMIT || si.h > DECODE_HEIGHT_LIMIT)) {
        snprintf(err, errlen, "libvpx: too large");
        return -1;
    }
#endif
    if (vpx_codec_decode(&c->ctx, data, (unsigned int)size, NULL, 0) != VPX_CODEC_OK) {
        enc_err(&c->ctx, "failed to decode frame", err, errlen);
        return -1;
    }
    return 0;
}

/* The next picture: 1 with it, 0 when there are no more, -1 for a format not expected. */
int cvpx_dec_next(cvpx_dec *c, cpicture *p)
{
    vpx_image_t *img = vpx_codec_get_frame(&c->ctx, &c->iter);
    if (!img) return 0;
    memset(p, 0, sizeof(*p));
    p->width = img->d_w;
    p->height = img->d_h;
    p->hsub = img->x_chroma_shift;
    p->vsub = img->y_chroma_shift;
    p->depth = 8;
    p->rgb = img->cs == VPX_CS_SRGB && img->fmt == VPX_IMG_FMT_I444;
    switch (img->fmt) {
    case VPX_IMG_FMT_I420:
    case VPX_IMG_FMT_I422:
    case VPX_IMG_FMT_I440:
    case VPX_IMG_FMT_I444: break;
    default: return -1;
    }
    for (int i = 0; i < 3; i++) {
        p->planes[i] = img->planes[i];
        p->strides[i] = img->stride[i];
    }
    return 1;
}

void cvpx_dec_close(cvpx_dec *c)
{
    if (!c) return;
    vpx_codec_destroy(&c->ctx);
    free(c);
}

const char *cvpx_version(void) { return vpx_codec_version_str(); }
