/* A flat interface to SVT-AV1 for Rust, so Rust never depends on its configuration or buffer
 * layouts. The configuration is set the way FFmpeg's libavcodec/libsvtav1.c sets it for an
 * 8-bit yuv420p input with no colour information (see svtav1.rs). */
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "EbSvtAv1Enc.h"
#include "EbSvtAv1ErrorCodes.h"

/* Rust's side of the log (svtav1.rs). */
extern void captare_codecs_svtav1_log(int level, const char *msg);

static void log_cb(void *ctx, SvtAv1LogLevel level, const char *tag, const char *fmt, va_list args)
{
    char buf[1024];
    int n;
    (void)ctx;
    (void)tag;
    n = vsnprintf(buf, sizeof(buf), fmt, args);
    if (n < 0) return;
    n = (int)strlen(buf);
    while (n > 0 && (buf[n - 1] == '\n' || buf[n - 1] == '\r')) buf[--n] = 0;
    if (n == 0) return;
    captare_codecs_svtav1_log((int)level, buf);
}

enum { EOS_NOT_REACHED = 0, EOS_SENT, EOS_RECEIVED };

typedef struct csvt {
    EbComponentType *h;
    EbSvtAv1EncConfiguration cfg;
    EbBufferHeaderType in;
    EbSvtIOFormat io;
    EbBufferHeaderType *held; /* the last packet given out, released on the next call */
    int eos;
    int gop_size;
    int raw_size;
} csvt;

/* svt_av1_enc_release_out_buffer leaves the pointer as it was: forget it here, or it would be
 * given back twice. */
static void release_held(csvt *c)
{
    if (c->held) {
        svt_av1_enc_release_out_buffer(&c->held);
        c->held = NULL;
    }
}

void csvt_close(csvt *c)
{
    if (!c) return;
    release_held(c);
    if (c->h) {
        svt_av1_enc_deinit(c->h);
        svt_av1_enc_deinit_handle(c->h);
    }
    free(c);
}

static csvt *fail(csvt *c, char *err, int errlen, const char *what, EbErrorType e)
{
    snprintf(err, errlen, "SVT-AV1: %s (0x%x)", what, (unsigned)e);
    csvt_close(c);
    return NULL;
}

/* preset < -1: SVT-AV1's default (FFmpeg's -preset -2); crf / qp 0: not set; gop_size: FFmpeg's
 * -g (-1: SVT-AV1's default). keys/vals: svt_av1_enc_parse_parameter pairs applied as FFmpeg
 * applies -svtav1-params. *hdr / *hdr_len: the sequence header OBU (FFmpeg's extradata),
 * malloc'd. */
csvt *csvt_open(int width, int height, int fps_num, int fps_den, int preset, int crf, int qp, int gop_size, const char *const *keys,
                const char *const *vals, int n, uint8_t **hdr, int *hdr_len, char *err, int errlen)
{
    EbErrorType e;
    csvt *c = calloc(1, sizeof(*c));
    if (!c) return NULL;
    svt_av1_set_log_callback(log_cb, NULL);
    e = svt_av1_enc_init_handle(&c->h, &c->cfg);
    if (e != EB_ErrorNone) { c->h = NULL; return fail(c, err, errlen, "could not initialise the encoder handle", e); }
    c->gop_size = gop_size;
    EbSvtAv1EncConfiguration *p = &c->cfg;
    /* config_enc_params(), in its order. */
    if (preset >= -1) p->enc_mode = (int8_t)preset;
    p->max_bit_rate = 0; /* rc_max_rate */
    if (crf > 0) {
        p->qp = (uint32_t)crf;
        p->rate_control_mode = 0;
    } else if (qp > 0) {
        p->qp = (uint32_t)qp;
        p->rate_control_mode = 0;
        p->aq_mode = 0;
    }
    p->color_primaries = (EbColorPrimaries)2;            /* AVCOL_PRI_UNSPECIFIED */
    p->matrix_coefficients = (EbMatrixCoefficients)2;    /* AVCOL_SPC_UNSPECIFIED */
    p->transfer_characteristics = (EbTransferCharacteristics)2; /* AVCOL_TRC_UNSPECIFIED */
    p->color_range = (EbColorRange)0;                    /* unspecified range of a YUV format */
    if (gop_size > 1) p->intra_period_length = gop_size - 1;
    if (gop_size == 1) p->force_key_frames = 1;
    p->frame_rate_numerator = (uint32_t)fps_num;
    p->frame_rate_denominator = (uint32_t)fps_den;
    p->intra_refresh_type = (SvtAv1IntraRefreshType)2; /* libsvtav1's default flags +cgop: IDR, closed GOP */
    for (int i = 0; i < n; i++) {
        e = svt_av1_enc_parse_parameter(p, keys[i], vals[i]);
        if (e != EB_ErrorNone) {
            snprintf(err, errlen, "SVT-AV1 refused %s=%s", keys[i], vals[i]);
            csvt_close(c);
            return NULL;
        }
    }
    p->source_width = (uint32_t)width;
    p->source_height = (uint32_t)height;
    p->encoder_bit_depth = 8;
    p->encoder_color_format = EB_YUV420;

    e = svt_av1_enc_set_parameter(c->h, p);
    if (e != EB_ErrorNone) return fail(c, err, errlen, "bad parameters", e);
    e = svt_av1_enc_init(c->h);
    if (e != EB_ErrorNone) return fail(c, err, errlen, "could not start the encoder", e);

    EbBufferHeaderType *sh = NULL;
    e = svt_av1_enc_stream_header(c->h, &sh);
    if (e != EB_ErrorNone || !sh) return fail(c, err, errlen, "no stream header", e);
    *hdr = malloc(sh->n_filled_len ? sh->n_filled_len : 1);
    if (!*hdr) { svt_av1_enc_stream_header_release(sh); return fail(c, err, errlen, "out of memory", EB_ErrorInsufficientResources); }
    memcpy(*hdr, sh->p_buffer, sh->n_filled_len);
    *hdr_len = (int)sh->n_filled_len;
    svt_av1_enc_stream_header_release(sh);

    c->raw_size = width * height * 3 / 2;
    c->in.size = sizeof(c->in);
    c->in.p_buffer = (uint8_t *)&c->io;
    return c;
}

void csvt_free_buf(uint8_t *p) { free(p); }

/* One step of eb_receive_packet(): send a picture (planes NULL: the end of the stream, once), then
 * ask for one packet. Returns the packet's size with *out valid until the next call, 0 when none
 * is ready yet, -1 at the end of the stream, < -1 on error. */
int csvt_step(csvt *c, const uint8_t *const *planes, const int *strides, int64_t pts, int force_key, uint8_t **out, int64_t *opts,
              int64_t *odts, int *pic_type, uint32_t *flags)
{
    EbErrorType e;
    release_held(c);
    if (c->eos == EOS_RECEIVED) return -1;
    if (planes) {
        if (c->eos != EOS_NOT_REACHED) return -2;
        c->io.luma = (uint8_t *)planes[0];
        c->io.cb = (uint8_t *)planes[1];
        c->io.cr = (uint8_t *)planes[2];
        c->io.y_stride = (uint32_t)strides[0];
        c->io.cb_stride = (uint32_t)strides[1];
        c->io.cr_stride = (uint32_t)strides[2];
        {
            uint64_t filled = (uint64_t)strides[0] * (uint64_t)c->cfg.source_height + ((uint64_t)strides[1] + (uint64_t)strides[2]) * (uint64_t)((c->cfg.source_height + 1) / 2);
            if (filled > UINT32_MAX) return -3;
            c->in.n_filled_len = (uint32_t)filled;
        }
        c->in.flags = 0;
        c->in.p_app_private = NULL;
        c->in.pts = pts;
        c->in.pic_type = force_key ? EB_AV1_KEY_PICTURE : EB_AV1_INVALID_PICTURE;
        if (c->gop_size == 1) c->in.pic_type = EB_AV1_KEY_PICTURE;
        c->in.metadata = NULL;
        e = svt_av1_enc_send_picture(c->h, &c->in);
        if (e != EB_ErrorNone && e != EB_NoErrorFrameSkipped) return -3;
    } else if (c->eos == EOS_NOT_REACHED) {
        EbBufferHeaderType last;
        memset(&last, 0, sizeof(last));
        last.pic_type = EB_AV1_INVALID_PICTURE;
        last.flags = EB_BUFFERFLAG_EOS;
        e = svt_av1_enc_send_picture(c->h, &last);
        if (e != EB_ErrorNone) return -3;
        c->eos = EOS_SENT;
    }
    EbBufferHeaderType *pkt = NULL;
    e = svt_av1_enc_get_packet(c->h, &pkt, (uint8_t)(c->eos == EOS_SENT));
    if (e == EB_NoErrorEmptyQueue) return 0;
    if (e != EB_ErrorNone || !pkt) return -4;
    if (pkt->flags & EB_BUFFERFLAG_EOS) {
        c->eos = EOS_RECEIVED;
        svt_av1_enc_release_out_buffer(&pkt);
        return -1;
    }
    c->held = pkt;
    *out = pkt->p_buffer;
    *opts = pkt->pts;
    *odts = pkt->dts;
    *pic_type = (int)pkt->pic_type;
    *flags = pkt->flags;
    return (int)pkt->n_filled_len;
}

const char *csvt_version(void) { return svt_av1_get_version(); }

void csvt_describe(csvt *c, char *buf, int len)
{
    EbSvtAv1EncConfiguration *p = &c->cfg;
    snprintf(buf, len, "SVT-AV1 %s %ux%u preset=%d rc=%u crf/qp=%u aq=%u intra-period=%d refresh=%d fps=%u/%u", svt_av1_get_version(),
             p->source_width, p->source_height, (int)p->enc_mode, (unsigned)p->rate_control_mode, p->qp, (unsigned)p->aq_mode,
             p->intra_period_length, (int)p->intra_refresh_type, p->frame_rate_numerator, p->frame_rate_denominator);
}
