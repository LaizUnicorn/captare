// Several pictures decoded at the same time, each by one thread: libde265 itself decodes one
// after the other, with more threads only inside pictures made for it (WPP, tiles). Included
// by libde265's decctx.h (third_party/codecs/libde265.patch); the code is in de265-frames.cc.
#ifndef CAPTARE_DE265_FRAMES_H
#define CAPTARE_DE265_FRAMES_H

#include <stddef.h>
#include <stdint.h>
#include <memory>

class image_unit;
struct de265_image;

// The rows of coding tree blocks of one picture on their way: cleared, decoded, deblocked, then
// SAO. Each step follows the one before by a row, so that the pictures predicted from this one
// can begin long before it ends.
class picture_rows
{
public:
    explicit picture_rows(image_unit *u);

    // A slice at this block begins; the one after it begins at `next` (-1: there is none).
    void slice(int at, int next);
    // The block (x, y) is about to be decoded; all before it in its slice are. False: stop.
    bool block(int x, int y);
    // All slices are decoded.
    void finish();

private:
    int above(int x, int y) const;
    void clear(int rows);
    void decoded(int rows);
    void deblock(int row);
    void sao(int row);
    template <class P> void sao_plane(int row, int plane);
    template <class P> void sao_block(int x, int row, int plane, const P *in, ptrdiff_t in_stride);

    image_unit *unit;
    de265_image *img;
    int count, width, limit, last_x, last_y;
    int cleared, ready, filtered;
    bool deblocking, with_sao;
    // The row as it was before SAO, with a line more above and below.
    std::unique_ptr<uint8_t[]> copy[3];
    bool copied[3];
};

// The filters that have faster versions, for samples of at most 8 bits and more.
template <class P>
struct sample_filters
{
    // Each sample plus offsets[2 + sign(it - the one at +a) + sign(it - the one at +b)].
    void (*sao_edge)(P *dst, ptrdiff_t dst_stride, const P *src, ptrdiff_t src_stride, int w, int h, ptrdiff_t a, ptrdiff_t b, const int8_t *offsets, int max);
    // Each sample plus offsets[sample >> shift].
    void (*sao_band)(P *dst, ptrdiff_t dst_stride, const P *src, ptrdiff_t src_stride, int w, int h, const int8_t *offsets, int shift, int max);
};
extern sample_filters<uint8_t> filters_8;
extern sample_filters<uint16_t> filters_16;
void plain_filters(sample_filters<uint8_t> *, sample_filters<uint16_t> *);
void captare_de265_filters_avx2(sample_filters<uint8_t> *, sample_filters<uint16_t> *);

#endif
