/* A flat interface to libx264 for Rust, so Rust never depends on x264_param_t's layout.
 * The parameters are set the way FFmpeg's libavcodec/libx264.c sets them (see x264.rs). */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "x264.h"

typedef struct cx264 {
    x264_t *enc;
    x264_param_t p;
    x264_picture_t in, out;
} cx264;

/* keys/vals: x264_param_parse pairs applied after the preset. */
cx264 *cx264_open(int width, int height, int csp, int fps_num, int fps_den, int tb_num, int tb_den, const char *preset, const char *tune,
                  const char *const *keys, const char *const *vals, int n, char *err, int errlen)
{
    cx264 *c = calloc(1, sizeof(*c));
    if (!c) return NULL;
    x264_param_default(&c->p);
    if (x264_param_default_preset(&c->p, preset, tune) < 0) {
        snprintf(err, errlen, "unknown x264 preset %s / tune %s", preset ? preset : "-", tune ? tune : "-");
        free(c);
        return NULL;
    }
    c->p.i_log_level = X264_LOG_WARNING;
    c->p.i_csp = csp;
    c->p.i_bitdepth = 8;
    c->p.i_width = width;
    c->p.i_height = height;
    c->p.i_timebase_num = tb_num;
    c->p.i_timebase_den = tb_den;
    c->p.i_fps_num = fps_num;
    c->p.i_fps_den = fps_den;
    c->p.i_threads = X264_THREADS_AUTO;
    c->p.b_open_gop = 0;
    c->p.b_repeat_headers = 0;
    for (int i = 0; i < n; i++) {
        if (x264_param_parse(&c->p, keys[i], vals[i]) < 0) {
            snprintf(err, errlen, "x264 refused %s=%s", keys[i], vals[i]);
            free(c);
            return NULL;
        }
    }
    c->enc = x264_encoder_open(&c->p);
    if (!c->enc) {
        snprintf(err, errlen, "x264 could not start an encoder for %dx%d", width, height);
        free(c);
        return NULL;
    }
    x264_encoder_parameters(c->enc, &c->p);
    x264_picture_init(&c->in);
    c->in.img.i_csp = csp;
    return c;
}

/* The parameter sets: SPS/PPS into ps (Annex B), the encoder's SEI into sei. */
int cx264_headers(cx264 *c, uint8_t **ps, int *ps_len, uint8_t **sei, int *sei_len)
{
    x264_nal_t *nal;
    int nnal;
    if (x264_encoder_headers(c->enc, &nal, &nnal) < 0) return -1;
    int total = 0;
    for (int i = 0; i < nnal; i++) total += nal[i].i_payload;
    uint8_t *a = malloc(total), *b = malloc(total);
    if (!a || !b) { free(a); free(b); return -1; }
    int na = 0, nb = 0;
    for (int i = 0; i < nnal; i++) {
        if (nal[i].i_type == NAL_SEI) { memcpy(b + nb, nal[i].p_payload, nal[i].i_payload); nb += nal[i].i_payload; }
        else { memcpy(a + na, nal[i].p_payload, nal[i].i_payload); na += nal[i].i_payload; }
    }
    *ps = a; *ps_len = na; *sei = b; *sei_len = nb;
    return 0;
}

void cx264_free_buf(uint8_t *p) { free(p); }

/* Encode one picture (planes NULL: flush a delayed one). Returns the byte count written to
 * *out (Annex B, valid until the next call), 0 when nothing came out, < 0 on error. */
int cx264_encode(cx264 *c, const uint8_t *const *planes, const int *strides, int nplanes, int64_t pts, int force_key,
                 uint8_t **out, int64_t *opts, int64_t *odts, int *key)
{
    x264_nal_t *nal;
    int nnal, size;
    x264_picture_t *pin = NULL;
    if (planes) {
        c->in.i_pts = pts;
        c->in.i_type = force_key ? X264_TYPE_IDR : X264_TYPE_AUTO;
        c->in.img.i_plane = nplanes;
        for (int i = 0; i < nplanes && i < 4; i++) { c->in.img.plane[i] = (uint8_t *)planes[i]; c->in.img.i_stride[i] = strides[i]; }
        pin = &c->in;
    }
    size = x264_encoder_encode(c->enc, &nal, &nnal, pin, &c->out);
    if (size < 0) return -1;
    if (size == 0 || nnal == 0) return 0;
    *out = nal[0].p_payload; /* x264 keeps the payloads contiguous */
    *opts = c->out.i_pts;
    *odts = c->out.i_dts;
    *key = c->out.b_keyframe;
    return size;
}

int cx264_delayed(cx264 *c) { return x264_encoder_delayed_frames(c->enc); }

/* The settings x264 ended up with, for the log. */
void cx264_describe(cx264 *c, char *buf, int len)
{
    snprintf(buf, len, "%dx%d threads=%d bframes=%d keyint=%d rc=%d crf=%.1f qp=%d", c->p.i_width, c->p.i_height, c->p.i_threads, c->p.i_bframe,
             c->p.i_keyint_max, c->p.rc.i_rc_method, c->p.rc.f_rf_constant, c->p.rc.i_qp_constant);
}

int cx264_bframes(cx264 *c) { return c->p.i_bframe; }

void cx264_close(cx264 *c)
{
    if (!c) return;
    if (c->enc) x264_encoder_close(c->enc);
    free(c);
}
