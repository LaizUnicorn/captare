// AVX2 versions of libde265's functions for samples of 9 to 12 bits, for which it has only
// plain C++. Each gives exactly what the function it replaces gives (the test in shim/de265-acceleration.cc).
// Compiled for AVX2: nothing here runs, not even an inline function of a shared header, before
// captare_de265_acceleration (shim/de265-acceleration.cc) has seen that the processor has it.
#include <immintrin.h>
#include <stddef.h>
#include <stdint.h>
#include "libde265/acceleration.h"
#include "libde265/fallback-dct.h"
#include "de265-frames.h"

namespace {

// How far the rows of the temporary blocks are apart: the widest block.
enum { ROW = 64 };

// `n` samples (even, at most 16); nothing beyond them is read.
inline __m256i load(const void *p, int n)
{
    if (n >= 16) return _mm256_loadu_si256((const __m256i *)p);
    if (n == 8) return _mm256_castsi128_si256(_mm_loadu_si128((const __m128i *)p));
    alignas(32) static const int32_t on[16] = {-1, -1, -1, -1, -1, -1, -1, -1, 0, 0, 0, 0, 0, 0, 0, 0};
    return _mm256_maskload_epi32((const int *)p, _mm256_loadu_si256((const __m256i *)(on + 8 - n / 2)));
}

inline void store(void *to, __m256i v, int n)
{
    if (n >= 16) {
        _mm256_storeu_si256((__m256i *)to, v);
        return;
    }
    uint16_t *p = (uint16_t *)to;
    __m128i x = _mm256_castsi256_si128(v);
    if (n >= 8) {
        _mm_storeu_si128((__m128i *)p, x);
        x = _mm256_extracti128_si256(v, 1);
        p += 8;
        n -= 8;
    }
    if (n >= 4) {
        _mm_storel_epi64((__m128i *)p, x);
        x = _mm_srli_si128(x, 8);
        p += 4;
        n -= 4;
    }
    if (n >= 2) *(int32_t *)p = _mm_cvtsi128_si32(x);
}

// Two filter taps for _mm256_madd_epi16.
inline __m256i pair(int a, int b) { return _mm256_set1_epi32((int)((uint32_t)(uint16_t)a | (uint32_t)(uint16_t)b << 16)); }

const int8_t LUMA[4][8] = {{0, 0, 0, 64, 0, 0, 0, 0}, {-1, 4, -10, 58, 17, -5, 1, 0}, {-1, 4, -11, 40, 40, -11, 4, -1}, {0, 1, -5, 17, 58, -10, 4, -1}};
const int8_t CHROMA[8][4] = {{0, 64, 0, 0}, {-2, 58, 10, -2}, {-4, 54, 16, -2}, {-6, 46, 28, -4}, {-4, 36, 36, -4}, {-4, 28, 46, -6}, {-2, 16, 54, -4}, {-2, 10, 58, -2}};

// One pass of a filter of TAPS taps over samples `step` apart, the first one at `src`.
template <int TAPS>
inline void pass(int16_t *dst, ptrdiff_t dst_stride, const int16_t *src, ptrdiff_t src_stride, ptrdiff_t step, int width, int height, const int8_t *c, int shift)
{
    __m256i taps[TAPS / 2];
    for (int i = 0; i < TAPS / 2; i++) taps[i] = pair(c[2 * i], c[2 * i + 1]);
    const __m128i s = _mm_cvtsi32_si128(shift);
    for (int y = 0; y < height; y++, dst += dst_stride, src += src_stride) {
        for (int x = 0; x < width; x += 16) {
            const int n = width - x;
            __m256i lo = _mm256_setzero_si256(), hi = lo;
            for (int i = 0; i < TAPS / 2; i++) {
                // A tap of 0 may be beyond the picture's memory.
                const __m256i a = c[2 * i] ? load(src + x + 2 * i * step, n) : _mm256_setzero_si256();
                const __m256i b = c[2 * i + 1] ? load(src + x + (2 * i + 1) * step, n) : _mm256_setzero_si256();
                lo = _mm256_add_epi32(lo, _mm256_madd_epi16(_mm256_unpacklo_epi16(a, b), taps[i]));
                hi = _mm256_add_epi32(hi, _mm256_madd_epi16(_mm256_unpackhi_epi16(a, b), taps[i]));
            }
            store(dst + x, _mm256_packs_epi32(_mm256_sra_epi32(lo, s), _mm256_sra_epi32(hi, s)), n);
        }
    }
}

// The fractional position in both directions (0: none, but not in both).
template <int TAPS>
inline void interpolate(int16_t *dst, ptrdiff_t dst_stride, const uint16_t *src16, ptrdiff_t src_stride, int width, int height, const int8_t *h, const int8_t *v, int bit_depth)
{
    // At most 12 bits: the samples are positive as signed ones too.
    const int16_t *src = (const int16_t *)src16;
    const int before = TAPS / 2 - 1, shift1 = bit_depth - 8;
    if (!v) {
        pass<TAPS>(dst, dst_stride, src - before, src_stride, 1, width, height, h, shift1);
    } else if (!h) {
        pass<TAPS>(dst, dst_stride, src - before * src_stride, src_stride, src_stride, width, height, v, shift1);
    } else {
        alignas(32) int16_t rows[(ROW + 7) * ROW];
        const int first = v[0] ? 0 : 1, last = v[TAPS - 1] ? 0 : 1;
        pass<TAPS>(rows + first * ROW, ROW, src + (first - before) * src_stride - before, src_stride, 1, width, height + TAPS - 1 - first - last, h, shift1);
        pass<TAPS>(dst, dst_stride, rows, ROW, ROW, width, height, v, 6);
    }
}

void copy(int16_t *dst, ptrdiff_t dst_stride, const uint16_t *src, ptrdiff_t src_stride, int width, int height, int bit_depth)
{
    const __m128i s = _mm_cvtsi32_si128(14 - bit_depth);
    for (int y = 0; y < height; y++, dst += dst_stride, src += src_stride)
        for (int x = 0; x < width; x += 16) store(dst + x, _mm256_sll_epi16(load(src + x, width - x), s), width - x);
}

template <int X, int Y>
void qpel(int16_t *dst, ptrdiff_t dst_stride, const uint16_t *src, ptrdiff_t src_stride, int width, int height, int16_t *, int bit_depth)
{
    if (X == 0 && Y == 0)
        copy(dst, dst_stride, src, src_stride, width, height, bit_depth);
    else
        interpolate<8>(dst, dst_stride, src, src_stride, width, height, X ? LUMA[X] : nullptr, Y ? LUMA[Y] : nullptr, bit_depth);
}

void epel(int16_t *dst, ptrdiff_t dst_stride, const uint16_t *src, ptrdiff_t src_stride, int width, int height, int mx, int my, int16_t *, int bit_depth)
{
    if (!mx && !my)
        copy(dst, dst_stride, src, src_stride, width, height, bit_depth);
    else
        interpolate<4>(dst, dst_stride, src, src_stride, width, height, mx ? CHROMA[mx] : nullptr, my ? CHROMA[my] : nullptr, bit_depth);
}

void epel_copy(int16_t *dst, ptrdiff_t dst_stride, const uint16_t *src, ptrdiff_t src_stride, int width, int height, int, int, int16_t *, int bit_depth)
{
    copy(dst, dst_stride, src, src_stride, width, height, bit_depth);
}

void unweighted(uint16_t *dst, ptrdiff_t dst_stride, const int16_t *src, ptrdiff_t src_stride, int width, int height, int bit_depth)
{
    const int shift = 14 - bit_depth;
    const __m128i s = _mm_cvtsi32_si128(shift);
    const __m256i round = _mm256_set1_epi16((short)(1 << (shift - 1))), zero = _mm256_setzero_si256(), max = _mm256_set1_epi16((short)((1 << bit_depth) - 1));
    for (int y = 0; y < height; y++, dst += dst_stride, src += src_stride)
        for (int x = 0; x < width; x += 16) {
            const __m256i v = _mm256_sra_epi16(_mm256_adds_epi16(load(src + x, width - x), round), s);
            store(dst + x, _mm256_min_epi16(_mm256_max_epi16(v, zero), max), width - x);
        }
}

void average(uint16_t *dst, ptrdiff_t dst_stride, const int16_t *a, const int16_t *b, ptrdiff_t src_stride, int width, int height, int bit_depth)
{
    const int shift = 15 - bit_depth;
    const __m128i s = _mm_cvtsi32_si128(shift);
    const __m256i round = _mm256_set1_epi32(1 << (shift - 1)), one = _mm256_set1_epi16(1), max = _mm256_set1_epi16((short)((1 << bit_depth) - 1));
    for (int y = 0; y < height; y++, dst += dst_stride, a += src_stride, b += src_stride)
        for (int x = 0; x < width; x += 16) {
            const __m256i p = load(a + x, width - x), q = load(b + x, width - x);
            const __m256i lo = _mm256_madd_epi16(_mm256_unpacklo_epi16(p, q), one), hi = _mm256_madd_epi16(_mm256_unpackhi_epi16(p, q), one);
            const __m256i v = _mm256_packus_epi32(_mm256_sra_epi32(_mm256_add_epi32(lo, round), s), _mm256_sra_epi32(_mm256_add_epi32(hi, round), s));
            store(dst + x, _mm256_min_epu16(v, max), width - x);
        }
}

// The 32-point transform's factors (8.6.4.2): the smaller ones' are every 2nd, 4th and 8th row.
struct Dct {
    int16_t m[32][32];
    Dct()
    {
        // By the angle, in 64ths of half a turn.
        static const int8_t at[33] = {64, 90, 90, 90, 89, 88, 87, 85, 83, 82, 80, 78, 75, 73, 70, 67, 64, 61, 57, 54, 50, 46, 43, 38, 36, 31, 25, 22, 18, 13, 9, 4, 0};
        for (int k = 0; k < 32; k++)
            for (int n = 0; n < 32; n++) {
                int a = k * (2 * n + 1) % 128;
                if (a > 64) a = 128 - a;
                m[k][n] = (int16_t)(a > 32 ? -at[64 - a] : at[a]);
            }
    }
};

inline void transpose8(const int16_t *in, ptrdiff_t in_stride, int16_t *out, ptrdiff_t out_stride)
{
    __m128i r[8], t[8];
    for (int i = 0; i < 8; i++) r[i] = _mm_loadu_si128((const __m128i *)(in + i * in_stride));
    for (int i = 0; i < 4; i++) {
        t[2 * i] = _mm_unpacklo_epi16(r[2 * i], r[2 * i + 1]);
        t[2 * i + 1] = _mm_unpackhi_epi16(r[2 * i], r[2 * i + 1]);
    }
    for (int i = 0; i < 2; i++) {
        r[i] = _mm_unpacklo_epi32(t[i], t[i + 2]);
        r[i + 2] = _mm_unpackhi_epi32(t[i], t[i + 2]);
        r[i + 4] = _mm_unpacklo_epi32(t[i + 4], t[i + 6]);
        r[i + 6] = _mm_unpackhi_epi32(t[i + 4], t[i + 6]);
    }
    const int from[4] = {0, 2, 1, 3};
    for (int i = 0; i < 4; i++) {
        _mm_storeu_si128((__m128i *)(out + 2 * i * out_stride), _mm_unpacklo_epi64(r[from[i]], r[from[i] + 4]));
        _mm_storeu_si128((__m128i *)(out + (2 * i + 1) * out_stride), _mm_unpackhi_epi64(r[from[i]], r[from[i] + 4]));
    }
}

// The columns of `in` (N by N, only its first `rows` rows not zero) transformed into `out`.
template <int N>
inline void columns(const Dct &d, const int16_t *in, int16_t *out, int rows, int shift)
{
    const __m128i s = _mm_cvtsi32_si128(shift);
    const __m256i round = _mm256_set1_epi32(1 << (shift - 1));
    const int every = 32 / N, wide = N < 16 ? N : 16;
    for (int c = 0; c < N; c += 16) {
        // Rows 0 and 2, 1 and 3, 4 and 6 and so on side by side.
        __m256i lo[N / 2], hi[N / 2];
        int pairs = 0;
        for (int j = 0; j < rows; j += 4)
            for (int odd = 0; odd < 2; odd++, pairs++) {
                const __m256i a = load(in + (j + odd) * N + c, wide), b = load(in + (j + odd + 2) * N + c, wide);
                lo[pairs] = _mm256_unpacklo_epi16(a, b);
                hi[pairs] = _mm256_unpackhi_epi16(a, b);
            }
        for (int i = 0; i < N / 2; i++) {
            __m256i l[2] = {round, _mm256_setzero_si256()}, h[2] = {round, _mm256_setzero_si256()};
            for (int p = 0; p < pairs; p++) {
                const int j = p / 2 * 4 + p % 2;
                const __m256i f = pair(d.m[j * every][i], d.m[(j + 2) * every][i]);
                l[p % 2] = _mm256_add_epi32(l[p % 2], _mm256_madd_epi16(lo[p], f));
                h[p % 2] = _mm256_add_epi32(h[p % 2], _mm256_madd_epi16(hi[p], f));
            }
            // Even rows are the same from both ends, odd ones the opposite.
            store(out + i * N + c, _mm256_packs_epi32(_mm256_sra_epi32(_mm256_add_epi32(l[0], l[1]), s), _mm256_sra_epi32(_mm256_add_epi32(h[0], h[1]), s)), wide);
            store(out + (N - 1 - i) * N + c, _mm256_packs_epi32(_mm256_sra_epi32(_mm256_sub_epi32(l[0], l[1]), s), _mm256_sra_epi32(_mm256_sub_epi32(h[0], h[1]), s)), wide);
        }
    }
}

// One more than the last row that is not all zero.
template <int N>
inline int used(const int16_t *in)
{
    for (int r = N; r > 0; r--)
        for (int c = 0; c < N; c += 16) {
            const __m256i v = load(in + (r - 1) * N + c, N);
            if (!_mm256_testz_si256(v, v)) return r;
        }
    return 0;
}


template <int N, void (*PLAIN)(uint16_t *, const int16_t *, ptrdiff_t, int)>
void idct(uint16_t *dst, const int16_t *coeffs, ptrdiff_t stride, int bit_depth)
{
    static const Dct d;
    if (bit_depth > 12) {
        PLAIN(dst, coeffs, stride, bit_depth);
        return;
    }
    alignas(32) int16_t a[N * N], b[N * N];
    columns<N>(d, coeffs, a, used<N>(coeffs), 7);
    for (int y = 0; y < N; y += 8)
        for (int x = 0; x < N; x += 8) transpose8(a + y * N + x, N, b + x * N + y, N);
    // What saturates here is beyond what any sample can hold.
    columns<N>(d, b, a, used<N>(b), 20 - bit_depth);
    for (int y = 0; y < N; y += 8)
        for (int x = 0; x < N; x += 8) transpose8(a + y * N + x, N, b + x * N + y, N);
    const __m256i zero = _mm256_setzero_si256(), max = _mm256_set1_epi16((short)((1 << bit_depth) - 1));
    for (int y = 0; y < N; y++)
        for (int x = 0; x < N; x += 16) {
            const __m256i v = _mm256_adds_epi16(load(dst + y * stride + x, N), load(b + y * N + x, N));
            store(dst + y * stride + x, _mm256_min_epi16(_mm256_max_epi16(v, zero), max), N);
        }
}

// --- sample adaptive offset ---

// The first `n` bytes of `v` (at most 32), the rest as it was: the memory reaches that far.
inline void put(void *to, __m256i v, int n)
{
    if (n < 32) {
        alignas(32) static const int8_t on[64] = {-1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1};
        v = _mm256_blendv_epi8(_mm256_loadu_si256((const __m256i *)to), v, _mm256_loadu_si256((const __m256i *)(on + 32 - n)));
    }
    _mm256_storeu_si256((__m256i *)to, v);
}

inline __m256i all(const void *p) { return _mm256_loadu_si256((const __m256i *)p); }

void sao_edge_8(uint8_t *dst, ptrdiff_t dst_stride, const uint8_t *src, ptrdiff_t src_stride, int w, int h, ptrdiff_t a, ptrdiff_t b, const int8_t *offsets, int)
{
    const __m256i sign = _mm256_set1_epi8(-128), two = _mm256_set1_epi8(2);
    const __m256i table = _mm256_broadcastsi128_si256(_mm_setr_epi8(offsets[0], offsets[1], offsets[2], offsets[3], offsets[4], 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0));
    for (int y = 0; y < h; y++, dst += dst_stride, src += src_stride)
        for (int x = 0; x < w; x += 32) {
            const __m256i v = _mm256_xor_si256(all(src + x), sign), p = _mm256_xor_si256(all(src + x + a), sign), q = _mm256_xor_si256(all(src + x + b), sign);
            __m256i i = _mm256_add_epi8(two, _mm256_sub_epi8(_mm256_cmpgt_epi8(p, v), _mm256_cmpgt_epi8(v, p)));
            i = _mm256_add_epi8(i, _mm256_sub_epi8(_mm256_cmpgt_epi8(q, v), _mm256_cmpgt_epi8(v, q)));
            put(dst + x, _mm256_xor_si256(_mm256_adds_epi8(v, _mm256_shuffle_epi8(table, i)), sign), w - x);
        }
}

// For at most 12 bits.
void sao_edge_16(uint16_t *dst, ptrdiff_t dst_stride, const uint16_t *src, ptrdiff_t src_stride, int w, int h, ptrdiff_t a, ptrdiff_t b, const int8_t *offsets, int max)
{
    if (max > 4095) {
        sample_filters<uint8_t> f8;
        sample_filters<uint16_t> f16;
        plain_filters(&f8, &f16);
        f16.sao_edge(dst, dst_stride, src, src_stride, w, h, a, b, offsets, max);
        return;
    }
    const __m256i two = _mm256_set1_epi16(2), top = _mm256_set1_epi16((short)max), zero = _mm256_setzero_si256(), high = _mm256_set1_epi16((short)0x8000);
    const __m256i table = _mm256_broadcastsi128_si256(_mm_setr_epi8(offsets[0], offsets[1], offsets[2], offsets[3], offsets[4], 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0));
    for (int y = 0; y < h; y++, dst += dst_stride, src += src_stride)
        for (int x = 0; x < w; x += 16) {
            const __m256i v = all(src + x), p = all(src + x + a), q = all(src + x + b);
            __m256i i = _mm256_add_epi16(two, _mm256_sub_epi16(_mm256_cmpgt_epi16(p, v), _mm256_cmpgt_epi16(v, p)));
            i = _mm256_add_epi16(i, _mm256_sub_epi16(_mm256_cmpgt_epi16(q, v), _mm256_cmpgt_epi16(v, q)));
            // The offset into the high byte, and down again with its sign.
            const __m256i o = _mm256_srai_epi16(_mm256_shuffle_epi8(table, _mm256_or_si256(_mm256_slli_epi16(i, 8), _mm256_srli_epi16(high, 8))), 8);
            put(dst + x, _mm256_min_epi16(_mm256_max_epi16(_mm256_add_epi16(v, o), zero), top), 2 * (w - x));
        }
}

void sao_band_8(uint8_t *dst, ptrdiff_t dst_stride, const uint8_t *src, ptrdiff_t src_stride, int w, int h, const int8_t *offsets, int, int)
{
    const __m256i sign = _mm256_set1_epi8(-128), low = _mm256_set1_epi8(31);
    const __m256i t0 = _mm256_broadcastsi128_si256(_mm_loadu_si128((const __m128i *)offsets)), t1 = _mm256_broadcastsi128_si256(_mm_loadu_si128((const __m128i *)(offsets + 16)));
    for (int y = 0; y < h; y++, dst += dst_stride, src += src_stride)
        for (int x = 0; x < w; x += 32) {
            const __m256i v = all(src + x), i = _mm256_and_si256(_mm256_srli_epi16(v, 3), low);
            const __m256i o = _mm256_blendv_epi8(_mm256_shuffle_epi8(t0, i), _mm256_shuffle_epi8(t1, i), _mm256_slli_epi16(i, 3));
            put(dst + x, _mm256_xor_si256(_mm256_adds_epi8(_mm256_xor_si256(v, sign), o), sign), w - x);
        }
}

void sao_band_16(uint16_t *dst, ptrdiff_t dst_stride, const uint16_t *src, ptrdiff_t src_stride, int w, int h, const int8_t *offsets, int shift, int max)
{
    if (max > 4095) {
        sample_filters<uint8_t> f8;
        sample_filters<uint16_t> f16;
        plain_filters(&f8, &f16);
        f16.sao_band(dst, dst_stride, src, src_stride, w, h, offsets, shift, max);
        return;
    }
    const __m128i s = _mm_cvtsi32_si128(shift);
    const __m256i low = _mm256_set1_epi16(31), top = _mm256_set1_epi16((short)max), zero = _mm256_setzero_si256();
    const __m256i t0 = _mm256_broadcastsi128_si256(_mm_loadu_si128((const __m128i *)offsets)), t1 = _mm256_broadcastsi128_si256(_mm_loadu_si128((const __m128i *)(offsets + 16)));
    for (int y = 0; y < h; y++, dst += dst_stride, src += src_stride)
        for (int x = 0; x < w; x += 16) {
            const __m256i v = all(src + x), i = _mm256_slli_epi16(_mm256_and_si256(_mm256_srl_epi16(v, s), low), 8);
            const __m256i o = _mm256_srai_epi16(_mm256_blendv_epi8(_mm256_shuffle_epi8(t0, i), _mm256_shuffle_epi8(t1, i), _mm256_slli_epi16(i, 3)), 8);
            put(dst + x, _mm256_min_epi16(_mm256_max_epi16(_mm256_add_epi16(v, o), zero), top), 2 * (w - x));
        }
}

} // namespace

void captare_de265_filters_avx2(sample_filters<uint8_t> *a, sample_filters<uint16_t> *b)
{
    a->sao_edge = sao_edge_8;
    a->sao_band = sao_band_8;
    b->sao_edge = sao_edge_16;
    b->sao_band = sao_band_16;
}

void captare_de265_avx2(acceleration_functions *f)
{
    f->put_unweighted_pred_16 = unweighted;
    f->put_weighted_pred_avg_16 = average;
    f->put_hevc_epel_16 = epel_copy;
    f->put_hevc_epel_h_16 = epel;
    f->put_hevc_epel_v_16 = epel;
    f->put_hevc_epel_hv_16 = epel;
    f->put_hevc_qpel_16[0][0] = qpel<0, 0>;
    f->put_hevc_qpel_16[0][1] = qpel<0, 1>;
    f->put_hevc_qpel_16[0][2] = qpel<0, 2>;
    f->put_hevc_qpel_16[0][3] = qpel<0, 3>;
    f->put_hevc_qpel_16[1][0] = qpel<1, 0>;
    f->put_hevc_qpel_16[1][1] = qpel<1, 1>;
    f->put_hevc_qpel_16[1][2] = qpel<1, 2>;
    f->put_hevc_qpel_16[1][3] = qpel<1, 3>;
    f->put_hevc_qpel_16[2][0] = qpel<2, 0>;
    f->put_hevc_qpel_16[2][1] = qpel<2, 1>;
    f->put_hevc_qpel_16[2][2] = qpel<2, 2>;
    f->put_hevc_qpel_16[2][3] = qpel<2, 3>;
    f->put_hevc_qpel_16[3][0] = qpel<3, 0>;
    f->put_hevc_qpel_16[3][1] = qpel<3, 1>;
    f->put_hevc_qpel_16[3][2] = qpel<3, 2>;
    f->put_hevc_qpel_16[3][3] = qpel<3, 3>;
    f->transform_add_16[1] = idct<8, transform_8x8_add_16_fallback>;
    f->transform_add_16[2] = idct<16, transform_16x16_add_16_fallback>;
    f->transform_add_16[3] = idct<32, transform_32x32_add_16_fallback>;
}
