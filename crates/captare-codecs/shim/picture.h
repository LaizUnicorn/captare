/* The pictures the decoders' shims hand to Rust (src/picture.rs): flat, so Rust never depends
 * on the libraries' own structs. */
#ifndef CAPTARE_PICTURE_H
#define CAPTARE_PICTURE_H
#include <stdint.h>

typedef struct cpicture {
    /* Y, U, V; valid until the next call to the decoder. */
    const uint8_t *planes[3];
    int64_t strides[3];
    /* What was given with the packet the picture came from. */
    int64_t id;
    int32_t width, height;
    /* How many times U and V are halved across and down; no U and V when gray. */
    int32_t hsub, vsub, gray;
    /* Bits a sample: two bytes each above 8. */
    int32_t depth;
    /* The planes are G, B, R. */
    int32_t rgb;
} cpicture;

#endif
