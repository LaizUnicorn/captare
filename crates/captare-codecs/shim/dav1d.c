/* A flat interface to dav1d for Rust, set up as FFmpeg's libavcodec/libdav1d.c does. */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "dav1d/dav1d.h"
#include "picture.h"

typedef struct cdav1d {
    Dav1dContext *ctx;
    Dav1dData data;
    Dav1dPicture pic;
} cdav1d;

cdav1d *cdav1d_open(int threads, unsigned max_pixels)
{
    Dav1dSettings s;
    cdav1d *c = calloc(1, sizeof(*c));
    if (!c) return NULL;
    dav1d_default_settings(&s);
    s.n_threads = threads;
    s.frame_size_limit = max_pixels;
    /* The highest spatial layer only. */
    s.all_layers = 0;
    s.logger.callback = NULL;
    if (dav1d_open(&c->ctx, &s) < 0) {
        free(c);
        return NULL;
    }
    return c;
}

/* A packet, copied; taken in by the calls to cdav1d_next that follow. */
int cdav1d_give(cdav1d *c, const uint8_t *data, size_t size, int64_t id)
{
    dav1d_data_unref(&c->data);
    uint8_t *to = dav1d_data_create(&c->data, size);
    if (!to) return -1;
    memcpy(to, data, size);
    c->data.m.timestamp = id;
    return 0;
}

/* The next picture: 1 with it (valid until the next call), 0 when more data is needed (or, at
 * the `end`, nothing is left), -1 when the data is broken (the rest of the packet is dropped).
 *
 * dav1d is asked for pictures only after giving it data, or at the end, as FFmpeg does: asked
 * without, it waits for every frame it has begun, which stops it decoding several at once, and
 * after a broken frame that can leave it waiting forever (drain_picture counts the frame's
 * place in the queue, dav1d_submit_frame counts it again). */
int cdav1d_next(cdav1d *c, int end, cpicture *p)
{
    dav1d_picture_unref(&c->pic);
    for (;;) {
        if (c->data.sz) {
            int r = dav1d_send_data(c->ctx, &c->data);
            if (r < 0 && r != DAV1D_ERR(EAGAIN)) {
                dav1d_data_unref(&c->data);
                return -1;
            }
        } else if (!end) {
            return 0;
        }
        int r = dav1d_get_picture(c->ctx, &c->pic);
        if (r >= 0) break;
        if (r != DAV1D_ERR(EAGAIN)) {
            dav1d_data_unref(&c->data);
            return -1;
        }
        /* Nothing yet, and nothing left to send. */
        if (!c->data.sz) return 0;
    }
    const Dav1dPicture *d = &c->pic;
    memset(p, 0, sizeof(*p));
    p->width = d->p.w;
    p->height = d->p.h;
    p->hsub = d->p.layout == DAV1D_PIXEL_LAYOUT_I420 || d->p.layout == DAV1D_PIXEL_LAYOUT_I422;
    p->vsub = d->p.layout == DAV1D_PIXEL_LAYOUT_I420;
    p->gray = d->p.layout == DAV1D_PIXEL_LAYOUT_I400;
    p->depth = d->p.bpc;
    p->rgb = d->seq_hdr && d->seq_hdr->mtrx == DAV1D_MC_IDENTITY && d->p.layout == DAV1D_PIXEL_LAYOUT_I444;
    p->id = d->m.timestamp;
    for (int i = 0; i < 3; i++) {
        p->planes[i] = d->data[i];
        p->strides[i] = d->stride[i > 0];
    }
    return 1;
}

/* Forgets what was given and not decoded yet, for another place in the stream. */
void cdav1d_reset(cdav1d *c)
{
    dav1d_data_unref(&c->data);
    dav1d_picture_unref(&c->pic);
    dav1d_flush(c->ctx);
}

void cdav1d_close(cdav1d *c)
{
    if (!c) return;
    dav1d_data_unref(&c->data);
    dav1d_picture_unref(&c->pic);
    dav1d_close(&c->ctx);
    free(c);
}

const char *cdav1d_version(void) { return dav1d_version(); }
