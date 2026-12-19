// Several pictures at the same time (de265-frames.h). A picture is given to a thread when all of
// its slices are there. The thread waits only where it needs lines of another picture that are
// not ready yet; that one always began earlier, so no two wait for each other.
#include "libde265/decctx.h"
#include "libde265/slice.h"
#include "libde265/util.h"
#include <algorithm>
#include <limits.h>
#include <string.h>

// deblock.cc
bool derive_edgeFlags_CTBRow(de265_image *, uint16_t);
void derive_boundaryStrength(de265_image *, bool, int, int, int, int);
void edge_filtering_luma(de265_image *, bool, int, int, int, int);
void edge_filtering_chroma(de265_image *, bool, int, int, int, int);

// --- waiting for lines of a picture ---

void de265_image::wait_for_lines(int lines) const
{
    if (lines_ready.load(std::memory_order_acquire) >= lines) return;
    std::unique_lock<std::mutex> lock(lines_mutex);
    while (lines_ready.load(std::memory_order_acquire) < lines) lines_cond.wait(lock);
}

void de265_image::set_lines_ready(int lines)
{
    std::unique_lock<std::mutex> lock(lines_mutex);
    lines_ready.store(lines, std::memory_order_release);
    lines_cond.notify_all();
}

// --- pictures given to the threads ---

class thread_task_picture : public thread_task
{
public:
    explicit thread_task_picture(image_unit *u) : unit(u) {}
    void work() override { unit->img->decctx->decode_picture(unit); }
    std::string name() const override { return "picture"; }

private:
    image_unit *unit;
};

// All slices of the picture are there. Its place among the pictures to show is settled here,
// in the order of the stream, not when it is decoded.
void decoder_context::give_picture(image_unit *unit)
{
    de265_image *img = unit->img;
    for (slice_unit *s : unit->slice_units) {
        if (s->flush_reorder_buffer) dpb.flush_reorder_buffer();
        remove_images_from_dpb(s->shdr->RemoveReferencesList);
    }

    // The thread finds the pictures it refers to here: the decoded picture buffer changes
    // meanwhile. Until it is done, their memory is not used for others.
    unit->references.assign(dpb.size(), nullptr);
    auto hold = [&](int id) {
        if (id < 0 || (size_t)id >= unit->references.size() || unit->references[id]) return;
        de265_image *r = dpb.get_image(id);
        r->users++;
        unit->references[id] = r;
    };
    for (slice_unit *s : unit->slice_units) {
        slice_segment_header *h = s->shdr;
        h->references = &unit->references;
        if (h->slice_type == SLICE_TYPE_I) continue;
        // What damaged data may name beyond the lists is their first picture.
        const int n[2] = {h->num_ref_idx_l0_active, h->slice_type == SLICE_TYPE_B ? h->num_ref_idx_l1_active : 0};
        for (int l = 0; l < 2; l++)
            for (int i = 0; i < MAX_NUM_REF_PICS; i++) {
                if (i >= n[l]) {
                    h->RefPicList[l][i] = h->RefPicList[0][0];
                    h->RefPicList_POC[l][i] = h->RefPicList_POC[0][0];
                    h->RefPicList_PicState[l][i] = h->RefPicList_PicState[0][0];
                    h->LongTermRefPic[l][i] = h->LongTermRefPic[0][0];
                }
                hold(h->RefPicList[l][i]);
            }
    }
    img->users++;
    img->set_lines_ready(0);
    push_picture_to_output_queue(unit);

    if (num_worker_threads == 0) {
        decode_picture(unit);
        delete unit;
        return;
    }
    given.push_back(unit);
    // Of large ones at most eight: more take memory and add little.
    const bool large = img->get_width(0) * (int64_t)img->get_height(0) > 4000000;
    while (given.size() > (size_t)(large ? std::min(num_worker_threads, 8) : num_worker_threads)) take_back_picture();
    thread_task_picture *t = new thread_task_picture(unit);
    unit->tasks.push_back(t);
    thread_pool_.add_task(t);
}

// Waits for the picture given first; false when there is none.
bool decoder_context::take_back_picture()
{
    if (given.empty()) return false;
    image_unit *u = given.front();
    {
        std::unique_lock<std::mutex> lock(given_mutex);
        while (!u->decoded) given_cond.wait(lock);
    }
    given.pop_front();
    delete u;
    return true;
}

// Whether the next picture to show is decoded, after waiting for it when asked to.
bool decoder_context::next_picture_is_decoded(bool wait)
{
    const de265_image *img = dpb.get_next_picture_in_output_queue();
    if (wait) img->wait_for_lines(INT_MAX);
    return img->lines_ready.load(std::memory_order_acquire) == INT_MAX;
}

void decoder_context::abandon_pictures()
{
    abandoned = true;
    while (take_back_picture()) {}
    abandoned = false;
}

void decoder_context::decode_picture(image_unit *unit)
{
    picture_rows rows(unit);
    unit->rows = &rows;
    for (size_t i = 0; i < unit->slice_units.size() && !abandoned; i++) {
        slice_unit *s = unit->slice_units[i];
        rows.slice(s->shdr->slice_segment_address, i + 1 < unit->slice_units.size() ? (int)unit->slice_units[i + 1]->shdr->slice_segment_address : -1);
        s->state = slice_unit::InProgress;
        decode_slice_unit_sequential(unit, s);
        s->state = slice_unit::Decoded;
    }
    rows.finish();
    unit->rows = nullptr;

    unit->img->set_lines_ready(INT_MAX);
    for (de265_image *r : unit->references)
        if (r) r->users--;
    unit->img->users--;
    // The unit is gone once this is seen.
    std::unique_lock<std::mutex> lock(given_mutex);
    unit->decoded = true;
    given_cond.notify_all();
}

// --- the rows of a picture ---

picture_rows::picture_rows(image_unit *u)
    : unit(u), img(u->img), limit(0), last_x(-1), last_y(-1), cleared(0), ready(0), filtered(0), copied{false, false, false}
{
    const seq_parameter_set &sps = img->get_sps();
    count = sps.PicHeightInCtbsY;
    width = sps.PicWidthInCtbsY;
    deblocking = !img->decctx->param_disable_deblocking;
    with_sao = sps.sample_adaptive_offset_enabled_flag && !img->decctx->param_disable_sao;
}

// How many whole rows are before this block in the order of decoding.
int picture_rows::above(int x, int y) const
{
    const pic_parameter_set &pps = img->get_pps();
    if (!pps.tiles_enabled_flag) return y;
    return pps.rowBd[pps.scan->TileIdRS[x + y * width] / pps.num_tile_columns];
}

void picture_rows::slice(int at, int next)
{
    const int blocks = width * count;
    limit = next < 0 || next >= blocks ? count : above(next % width, next / width);
    last_x = last_y = -1;
    if (at < blocks) decoded(std::min(above(at % width, at / width), limit));
}

bool picture_rows::block(int x, int y)
{
    if (y != last_y || x < last_x || x > last_x + 1) {
        if (img->decctx->abandoned.load(std::memory_order_relaxed)) return false;
        clear(y + 1);
        decoded(std::min(above(x, y), limit));
        last_y = y;
    }
    last_x = x;
    return true;
}

// Memory of earlier pictures is used again. What damage leaves out must not show them.
void picture_rows::clear(int rows)
{
    if (rows <= cleared) return;
    const int log2 = img->get_sps().Log2CtbSizeY;
    for (int c = 0; c < (img->get_chroma_format() == de265_chroma_mono ? 1 : 3); c++) {
        const int shift = c ? img->get_sps().get_chroma_shift_H(c) : 0;
        const ptrdiff_t line = img->get_image_stride(c) * img->get_bytes_per_pixel(c);
        const int from = std::min(cleared << log2 >> shift, img->get_height(c)), to = std::min(rows << log2 >> shift, img->get_height(c));
        memset(img->get_image_plane(c) + from * line, 0, (to - from) * line);
    }
    cleared = rows;
}

void picture_rows::decoded(int rows)
{
    if (rows <= ready) return;
    clear(rows);
    ready = rows;
    const int log2 = img->get_sps().Log2CtbSizeY;
    // The row after is predicted from the last line of this one as it is before all filters.
    for (; filtered < (ready == count ? count : ready - 1); filtered++) {
        if (deblocking) deblock(filtered);
        if (with_sao) {
            // It looks at a line of the row below.
            if (filtered > 0) sao(filtered - 1);
            if (filtered + 1 == count) sao(filtered);
            if (filtered > 0) img->set_lines_ready(filtered << log2);
        } else {
            // The row below still changes three lines.
            img->set_lines_ready(((filtered + 1) << log2) - 4);
        }
    }
}

void picture_rows::finish()
{
    limit = count;
    if (!img->decctx->abandoned) decoded(count);
}

void picture_rows::deblock(int row)
{
    if (!derive_edgeFlags_CTBRow(img, row)) return;
    const int units = img->get_sps().CtbSizeY / 4, from = row * units, to = std::min(from + units, img->get_deblk_height()), right = img->get_deblk_width();
    for (int pass = 0; pass < 2; pass++) {
        const bool vertical = pass == 0;
        derive_boundaryStrength(img, vertical, from, to, 0, right);
        edge_filtering_luma(img, vertical, from, to, 0, right);
        if (img->get_sps().ChromaArrayType != CHROMA_MONO) edge_filtering_chroma(img, vertical, from, to, 0, right);
    }
}

// --- sample adaptive offset (8.7.3) ---

enum { MARGIN = 64 };

void picture_rows::sao(int row)
{
    for (int c = 0; c < (img->get_sps().ChromaArrayType == CHROMA_MONO ? 1 : 3); c++) {
        if (img->high_bit_depth(c))
            sao_plane<uint16_t>(row, c);
        else
            sao_plane<uint8_t>(row, c);
    }
}

template <class P>
void picture_rows::sao_plane(int row, int c)
{
    const seq_parameter_set &sps = img->get_sps();
    auto wanted = [&](int x) {
        const slice_segment_header *h = img->get_SliceHeaderCtb(x, row);
        return h && (c ? h->slice_sao_chroma_flag : h->slice_sao_luma_flag) && (img->get_sao_info(x, row)->SaoTypeIdx >> (2 * c) & 3);
    };
    int first = 0;
    while (first < width && !wanted(first)) first++;
    if (first == width) {
        copied[c] = false;
        return;
    }
    const int high = sps.CtbSizeY >> (c ? sps.get_chroma_shift_H(c) : 0), top = row * high, lines = std::min(high, img->get_height(c) - top);
    const ptrdiff_t stride = img->get_image_stride(c), line = stride * sizeof(P), in_stride = stride + 2 * MARGIN / sizeof(P);
    const ptrdiff_t in_line = in_stride * sizeof(P);
    if (!copy[c]) copy[c].reset(new uint8_t[(high + 2) * in_line]());
    uint8_t *to = copy[c].get() + MARGIN;
    const uint8_t *from = img->get_image_plane(c) + top * line;
    // The line above, if its SAO is done: as it was, from the copy for it.
    if (copied[c])
        memcpy(to, to + high * in_line, line);
    else if (row > 0)
        memcpy(to, from - line, line);
    for (int y = 0; y < lines + (top + lines < img->get_height(c)); y++) memcpy(to + (y + 1) * in_line, from + y * line, line);
    copied[c] = true;
    for (int x = first; x < width; x++)
        if (wanted(x)) sao_block<P>(x, row, c, (const P *)(to + in_line), in_stride);
}

template <class P>
void picture_rows::sao_block(int bx, int by, int c, const P *in, ptrdiff_t in_stride)
{
    const seq_parameter_set &sps = img->get_sps();
    const pic_parameter_set &pps = img->get_pps();
    const sao_info *info = img->get_sao_info(bx, by);
    const sample_filters<P> &filters = *(const sample_filters<P> *)(sizeof(P) == 1 ? (const void *)&filters_8 : (const void *)&filters_16);
    const int shift_w = c ? sps.get_chroma_shift_W(c) : 0, shift_h = c ? sps.get_chroma_shift_H(c) : 0;
    const int x0 = bx << sps.Log2CtbSizeY >> shift_w, y0 = by << sps.Log2CtbSizeY >> shift_h;
    const int w = std::min(sps.CtbSizeY >> shift_w, img->get_width(c) - x0), h = std::min(sps.CtbSizeY >> shift_h, img->get_height(c) - y0);
    const ptrdiff_t stride = img->get_image_stride(c);
    P *out = (P *)img->get_image_plane(c) + y0 * stride + x0;
    in += x0;
    const int depth = c ? sps.BitDepth_C : sps.BitDepth_Y, max = (1 << depth) - 1;
    const auto *offset = info->saoOffsetVal[c];

    if ((info->SaoTypeIdx >> (2 * c) & 3) != 2) {
        int8_t band[32] = {};
        for (int k = 0; k < 4; k++) band[(k + info->sao_band_position[c]) & 31] = offset[k];
        filters.sao_band(out, stride, in, in_stride, w, h, band, depth - 5, max);
    } else {
        const int8_t by_sign[5] = {(int8_t)offset[0], (int8_t)offset[1], 0, (int8_t)offset[2], (int8_t)offset[3]};
        static const int dx[4] = {-1, 0, -1, 1}, dy[4] = {0, -1, -1, -1};
        const int type = info->SaoEoClass >> (2 * c) & 3, ax = dx[type], ay = dy[type];
        const ptrdiff_t a = ax + ay * in_stride;
        filters.sao_edge(out, stride, in, in_stride, w, h, a, -a, by_sign, max);

        // Back to what they were: samples that compare with one across a border not to be crossed.
        const slice_segment_header *here = img->get_SliceHeaderCtb(bx, by);
        bool use[3][3], all = true;
        for (int j = -1; j <= 1; j++)
            for (int i = -1; i <= 1; i++) {
                const int nx = bx + i, ny = by + j;
                bool ok = nx >= 0 && ny >= 0 && nx < width && ny < count;
                if (ok && (i || j)) {
                    const slice_segment_header *there = img->get_SliceHeaderCtb(nx, ny);
                    ok = there && !(there->SliceAddrRS < here->SliceAddrRS && !here->slice_loop_filter_across_slices_enabled_flag) &&
                         !(there->SliceAddrRS > here->SliceAddrRS && !there->slice_loop_filter_across_slices_enabled_flag) &&
                         (pps.loop_filter_across_tiles_enabled_flag || pps.scan->TileIdRS[nx + ny * width] == pps.scan->TileIdRS[bx + by * width]);
                }
                use[j + 1][i + 1] = ok;
                all &= ok;
            }
        if (!all) {
            auto side = [](int v, int n) { return v < 0 ? 0 : v >= n ? 2 : 1; };
            auto back = [&](int x, int y) {
                if (!use[side(y + ay, h)][side(x + ax, w)] || !use[side(y - ay, h)][side(x - ax, w)]) out[x + y * stride] = in[x + y * in_stride];
            };
            for (int x = 0; x < w; x++) {
                back(x, 0);
                back(x, h - 1);
            }
            for (int y = 0; y < h; y++) {
                back(0, y);
                back(w - 1, y);
            }
        }
    }

    // And blocks that no filter may change.
    if (img->get_CTB_has_pcm_or_cu_transquant_bypass(bx, by)) {
        const int bw = sps.MinCbSizeY >> shift_w, bh = sps.MinCbSizeY >> shift_h;
        for (int y = 0; y < h; y += bh)
            for (int x = 0; x < w; x += bw) {
                const int lx = (x0 + x) << shift_w, ly = (y0 + y) << shift_h;
                if ((sps.pcm_loop_filter_disable_flag && img->get_pcm_flag(lx, ly)) || img->get_cu_transquant_bypass(lx, ly))
                    for (int j = y; j < std::min(y + bh, h); j++) memcpy(out + x + j * stride, in + x + j * in_stride, std::min(bw, w - x) * sizeof(P));
            }
    }
}

// --- the filters in plain C++ ---

template <class P>
static void sao_edge(P *dst, ptrdiff_t dst_stride, const P *src, ptrdiff_t src_stride, int w, int h, ptrdiff_t a, ptrdiff_t b, const int8_t *offsets, int max)
{
    for (int y = 0; y < h; y++, dst += dst_stride, src += src_stride)
        for (int x = 0; x < w; x++) {
            const int v = src[x], p = src[x + a], q = src[x + b];
            dst[x] = (P)Clip3(0, max, v + offsets[2 + (v > p) - (v < p) + (v > q) - (v < q)]);
        }
}

template <class P>
static void sao_band(P *dst, ptrdiff_t dst_stride, const P *src, ptrdiff_t src_stride, int w, int h, const int8_t *offsets, int shift, int max)
{
    for (int y = 0; y < h; y++, dst += dst_stride, src += src_stride)
        for (int x = 0; x < w; x++) dst[x] = (P)Clip3(0, max, src[x] + offsets[src[x] >> shift & 31]);
}

void plain_filters(sample_filters<uint8_t> *a, sample_filters<uint16_t> *b)
{
    a->sao_edge = sao_edge<uint8_t>;
    a->sao_band = sao_band<uint8_t>;
    b->sao_edge = sao_edge<uint16_t>;
    b->sao_band = sao_band<uint16_t>;
}

sample_filters<uint8_t> filters_8;
sample_filters<uint16_t> filters_16;

// --- for shim/de265.c ---

extern "C" {
int cde265_decoded(de265_decoder_context *c, int wait)
{
    return ((decoder_context *)c)->next_picture_is_decoded(wait);
}

int cde265_wait_for_one(de265_decoder_context *c) { return ((decoder_context *)c)->take_back_picture(); }

void cde265_abandon(de265_decoder_context *c) { ((decoder_context *)c)->abandon_pictures(); }
}
