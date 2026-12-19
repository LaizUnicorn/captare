/* A flat interface to libde265 (HEVC) for Rust. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "libde265/de265.h"
#include "picture.h"

/* shim/de265-frames.cc */
int cde265_decoded(de265_decoder_context *, int wait);
int cde265_wait_for_one(de265_decoder_context *);

typedef struct cde265 {
    de265_decoder_context *ctx;
    int threads, ended;
    unsigned max_pixels;
} cde265;

static int start(cde265 *c)
{
    c->ctx = de265_new_decoder();
    if (!c->ctx) return -1;
    de265_get_security_limits(c->ctx)->max_image_size_pixels = c->max_pixels;
    /* Without threads it decodes all the same, more slowly. */
    if (c->threads > 1) de265_start_worker_threads(c->ctx, c->threads);
    return 0;
}

cde265 *cde265_open(int threads, unsigned max_pixels)
{
    cde265 *c = calloc(1, sizeof(*c));
    if (!c) return NULL;
    c->threads = threads;
    c->max_pixels = max_pixels;
    if (start(c) < 0) {
        free(c);
        return NULL;
    }
    return c;
}

/* One NAL unit, without its start code; decoded by the calls to cde265_next that follow. */
int cde265_give(cde265 *c, const uint8_t *data, int size, int64_t id)
{
    return de265_push_NAL(c->ctx, data, size, id, NULL) == DE265_OK ? 0 : -1;
}

/* (A picture ends where the next one begins: de265_push_end_of_frame would also give the
 * pictures held back for their order too early.) */

/* No more units come: the pictures held back for their order can be had. */
void cde265_end(cde265 *c)
{
    de265_flush_data(c->ctx);
    c->ended = 1;
}

/* The next picture: 1 with it (valid until the next call), 0 when more units are needed (or
 * nothing is left), -1 for an error, with its text; more may come after one. Several pictures
 * are decoded at the same time: one that is not ready yet is left for a later call, until the
 * end. (Giving a unit waits when too many are not.) */
int cde265_next(cde265 *c, cpicture *p, char *err, int errlen)
{
    const struct de265_image *img;
    /* Each turn takes in a unit, gives a picture or ends; the bound is for a decoder that
     * says there is more without doing either. */
    for (int idle = 0;;) {
        if (de265_peek_next_picture(c->ctx) && cde265_decoded(c->ctx, c->ended)) {
            img = de265_get_next_picture(c->ctx);
            break;
        }
        int more = 0, left = de265_get_number_of_NAL_units_pending(c->ctx);
        de265_error e = de265_decode(c->ctx, &more);
        if (e == DE265_ERROR_WAITING_FOR_INPUT_DATA) return 0;
        if (e == DE265_ERROR_IMAGE_BUFFER_FULL && cde265_wait_for_one(c->ctx)) continue;
        if (e != DE265_OK && e != DE265_ERROR_IMAGE_BUFFER_FULL) {
            snprintf(err, errlen, "libde265: %s", de265_get_error_text(e));
            return -1;
        }
        if (!more && !(de265_peek_next_picture(c->ctx) && cde265_decoded(c->ctx, c->ended))) return 0;
        idle = de265_get_number_of_NAL_units_pending(c->ctx) == left ? idle + 1 : 0;
        if (idle > 1000) {
            snprintf(err, errlen, "libde265: no progress");
            return -1;
        }
    }
    while (de265_get_warning(c->ctx) != DE265_OK) {}
    enum de265_chroma f = de265_get_chroma_format(img);
    memset(p, 0, sizeof(*p));
    p->width = de265_get_image_width(img, 0);
    p->height = de265_get_image_height(img, 0);
    p->hsub = f == de265_chroma_420 || f == de265_chroma_422;
    p->vsub = f == de265_chroma_420;
    p->gray = f == de265_chroma_mono;
    p->depth = de265_get_bits_per_pixel(img, 0);
    p->rgb = f == de265_chroma_444 && de265_get_image_matrix_coefficients(img) == 0;
    p->id = de265_get_image_PTS(img);
    if (!p->gray && de265_get_bits_per_pixel(img, 1) != p->depth) {
        snprintf(err, errlen, "libde265: luma and chroma of different depths are not supported");
        return -1;
    }
    for (int i = 0; i < (p->gray ? 1 : 3); i++) {
        int stride = 0;
        p->planes[i] = de265_get_image_plane(img, i, &stride);
        p->strides[i] = stride;
    }
    return 1;
}

/* Forgets everything, for another place in the stream. A new decoder: de265_reset leaves the
 * stream ended when it was. The old one stays when there is no memory for it. */
int cde265_reset(cde265 *c)
{
    de265_decoder_context *old = c->ctx;
    if (start(c) < 0) {
        c->ctx = old;
        return -1;
    }
    c->ended = 0;
    de265_free_decoder(old);
    return 0;
}

void cde265_close(cde265 *c)
{
    if (!c) return;
    de265_free_decoder(c->ctx);
    free(c);
}

const char *cde265_version(void) { return de265_get_version(); }
