// Which of libde265's functions are replaced on this processor: build/de265.rs has its decoder
// call captare_de265_acceleration after filling in the plain ones.
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include "config.h"
#include "libde265/acceleration.h"
#include "libde265/fallback.h"
#include "de265-frames.h"
#if defined(_MSC_VER) && defined(_M_X64)
#include <intrin.h>
#endif

#if HAVE_SSE4_1
void captare_de265_avx2(acceleration_functions *);

static bool has_avx2()
{
#ifdef _MSC_VER
    int r[4];
    __cpuid(r, 0);
    if (r[0] < 7) return false;
    __cpuid(r, 1);
    // The system saves the wide registers.
    if (!(r[2] & 1 << 27) || (_xgetbv(0) & 6) != 6) return false;
    __cpuidex(r, 7, 0);
    return r[1] & 1 << 5;
#else
    __builtin_cpu_init();
    return __builtin_cpu_supports("avx2");
#endif
}
#endif

void captare_de265_acceleration(acceleration_functions *f)
{
    static const bool avx2 = [] {
        plain_filters(&filters_8, &filters_16);
#if HAVE_SSE4_1
        if (has_avx2()) {
            captare_de265_filters_avx2(&filters_8, &filters_16);
            return true;
        }
#endif
        return false;
    }();
#if HAVE_SSE4_1
    if (avx2) captare_de265_avx2(f);
#else
    (void)f;
#endif
}

template <class P>
static int sao_differs(const sample_filters<P> &plain, const sample_filters<P> &fast, unsigned seed, int w, int h, int bits, bool extreme)
{
    auto rnd = [&seed]() { return (seed = seed * 1664525u + 1013904223u) >> 8; };
    enum { S = 80, H = 80 };
    static P src[S * H], d1[S * H], d2[S * H];
    const int max = (1 << bits) - 1, near = 1 + rnd() % 8;
    // Neighbours that are often the same, as in pictures.
    for (int i = 0; i < S * H; i++) {
        src[i] = extreme ? (rnd() & 1 ? max : 0) : (P)(rnd() % 4 ? max / 2 + rnd() % near : rnd() & max);
        d1[i] = d2[i] = 77;
    }
    const P *at = src + 4 * S + 4;
    int8_t by_sign[5], band[32];
    for (int8_t &o : by_sign) o = (int8_t)(rnd() % 249 - 124);
    for (int8_t &o : band) o = rnd() % 4 ? 0 : (int8_t)(rnd() % 249 - 124);
    static const int next[4] = {-1, -S, -S - 1, -S + 1};
    const int a = next[rnd() % 4];
    plain.sao_edge(d1 + S, S, at, S, w, h, a, -a, by_sign, max);
    fast.sao_edge(d2 + S, S, at, S, w, h, a, -a, by_sign, max);
    int bad = memcmp(d1, d2, sizeof(d1)) != 0;
    plain.sao_band(d1 + S, S, at, S, w, h, band, bits - 5, max);
    fast.sao_band(d2 + S, S, at, S, w, h, band, bits - 5, max);
    return bad + (memcmp(d1, d2, sizeof(d1)) != 0);
}

static int sao_differs(unsigned seed, int w, int h, int bits, bool extreme)
{
    static sample_filters<uint8_t> plain_8;
    static sample_filters<uint16_t> plain_16;
    plain_filters(&plain_8, &plain_16);
    w -= (int)(seed & 1);
    return sao_differs<uint8_t>(plain_8, filters_8, seed, w, h, 8, extreme) + sao_differs<uint16_t>(plain_16, filters_16, seed, w, h, bits, extreme);
}

// For the tests: how many results of the replacements differ from the plain functions', over
// random samples; -1 when nothing is replaced here.
extern "C" int cde265_acceleration_differs(unsigned seed, int rounds)
{
    static acceleration_functions plain, fast;
    init_acceleration_functions_fallback(&plain);
    fast = plain;
    captare_de265_acceleration(&fast);
    if (fast.put_unweighted_pred_16 == plain.put_unweighted_pred_16) return -1;
    auto rnd = [&seed]() { return (seed = seed * 1664525u + 1013904223u) >> 8; };
    enum { S = 80, H = 80 };
    static uint16_t src[S * H], d1[S * H], d2[S * H];
    static int16_t a[S * H], b[S * H], o1[S * H], o2[S * H], tmp[64 * 71], co[32 * 32];
    static const int widths[] = {2, 4, 6, 8, 12, 16, 24, 32, 48, 64};
    int bad = 0;
    for (int round = 0; round < rounds; round++) {
        const int bits = 9 + rnd() % 4, max = (1 << bits) - 1, w = widths[rnd() % 10], h = 2 + 2 * (rnd() % 32);
        const bool extreme = rnd() % 4 == 0;
        for (int i = 0; i < S * H; i++) {
            src[i] = extreme ? (rnd() & 1 ? max : 0) : rnd() & max;
            a[i] = extreme ? (rnd() & 1 ? 32767 : -32768) : (int16_t)rnd();
            b[i] = extreme ? (rnd() & 1 ? 32767 : -32768) : (int16_t)rnd();
            o1[i] = o2[i] = 77;
            d1[i] = d2[i] = src[i];
        }
        const uint16_t *at = src + 4 * S + 4;
        const int mx = rnd() % 8, my = rnd() % 8, x = rnd() % 4, y = rnd() % 4;
        plain.put_hevc_qpel_16[x][y](o1, S, at, S, w, h, tmp, bits);
        fast.put_hevc_qpel_16[x][y](o2, S, at, S, w, h, tmp, bits);
        bad += memcmp(o1, o2, sizeof(o1)) != 0;
        plain.put_hevc_epel_hv_16(o1, S, at, S, w, h, mx, my, tmp, bits);
        fast.put_hevc_epel_hv_16(o2, S, at, S, w, h, mx, my, tmp, bits);
        // (The plain one, made for two directions, does not shift when there is neither.)
        bad += (mx || my) && memcmp(o1, o2, sizeof(o1)) != 0;
        plain.put_hevc_epel_16(o1, S, at, S, w, h, 0, 0, tmp, bits);
        fast.put_hevc_epel_16(o2, S, at, S, w, h, 0, 0, tmp, bits);
        bad += memcmp(o1, o2, sizeof(o1)) != 0;
        plain.put_unweighted_pred_16(d1, S, a, S, w, h, bits);
        fast.put_unweighted_pred_16(d2, S, a, S, w, h, bits);
        bad += memcmp(d1, d2, sizeof(d1)) != 0;
        plain.put_weighted_pred_avg_16(d1, S, a, b, S, w, h, bits);
        fast.put_weighted_pred_avg_16(d2, S, a, b, S, w, h, bits);
        bad += memcmp(d1, d2, sizeof(d1)) != 0;
        bad += sao_differs(seed, w, h, bits, extreme);
        for (int size = 1; size < 4; size++) {
            const int n = 4 << size, depth = round % 8 == 7 ? 14 : bits;
            memset(co, 0, sizeof(co));
            // From a few coefficients in the corner to all of them, of any size.
            const int rows = 1 + rnd() % n, cols = 1 + rnd() % n, scale = rnd() % 14;
            for (int r = 0; r < rows; r++)
                for (int c = 0; c < cols; c++) co[r * n + c] = extreme ? (rnd() & 1 ? 32767 : -32768) : (int16_t)rnd() >> scale;
            for (int i = 0; i < S * H; i++) d1[i] = d2[i] = src[i];
            plain.transform_add_16[size](d1, co, S, depth);
            fast.transform_add_16[size](d2, co, S, depth);
            bad += memcmp(d1, d2, sizeof(d1)) != 0;
        }
    }
    return bad;
}
