/* A flat interface to libopus for Rust: the encoder and decoder ctl calls are variadic macros,
 * so they are made here. The encoder is set up the way FFmpeg's libavcodec/libopusenc.c sets it
 * up with its default options (see opus.rs). */
#include <stdint.h>
#include <stdio.h>
#include "opus.h"
#include "opus_multistream.h"

/* libopusenc.c with mapping_family -1 (its default): the older multistream API with the given
 * stream counts and libavcodec -> libopus channel map, then libopus_configure_encoder() with
 * the default options. Fills *lookahead (FFmpeg's initial_padding). */
OpusMSEncoder *copus_enc_open(int32_t sample_rate, int channels, int streams, int coupled, const unsigned char *mapping, int32_t bitrate,
                              int *lookahead, char *err, int errlen)
{
    int ret = OPUS_OK;
    OpusMSEncoder *enc = opus_multistream_encoder_create(sample_rate, channels, streams, coupled, mapping, OPUS_APPLICATION_AUDIO, &ret);
    if (ret != OPUS_OK || !enc) {
        snprintf(err, errlen, "Failed to create encoder: %s", opus_strerror(ret));
        return NULL;
    }
    ret = opus_multistream_encoder_ctl(enc, OPUS_SET_BITRATE(bitrate));
    if (ret != OPUS_OK) {
        snprintf(err, errlen, "Failed to set bitrate: %s", opus_strerror(ret));
        opus_multistream_encoder_destroy(enc);
        return NULL;
    }
    /* The rest only warns in FFmpeg when it fails. */
    opus_multistream_encoder_ctl(enc, OPUS_SET_COMPLEXITY(10));      /* compression_level default 10 */
    opus_multistream_encoder_ctl(enc, OPUS_SET_VBR(1));              /* vbr=on */
    opus_multistream_encoder_ctl(enc, OPUS_SET_VBR_CONSTRAINT(0));   /* vbr != constrained */
    opus_multistream_encoder_ctl(enc, OPUS_SET_PACKET_LOSS_PERC(0)); /* packet_loss 0 */
    opus_multistream_encoder_ctl(enc, OPUS_SET_INBAND_FEC(0));       /* fec 0 */
    opus_multistream_encoder_ctl(enc, OPUS_SET_DTX(0));              /* dtx 0 */
    /* no cutoff: OPUS_SET_MAX_BANDWIDTH is not called */
#ifdef OPUS_SET_PHASE_INVERSION_DISABLED_REQUEST
    opus_multistream_encoder_ctl(enc, OPUS_SET_PHASE_INVERSION_DISABLED(0)); /* apply_phase_inv 1 */
#endif
    *lookahead = 0;
    opus_multistream_encoder_ctl(enc, OPUS_GET_LOOKAHEAD(lookahead));
    return enc;
}

int copus_enc_encode(OpusMSEncoder *enc, const float *pcm, int frame_size, unsigned char *out, int32_t max)
{
    return opus_multistream_encode_float(enc, pcm, frame_size, out, max);
}

void copus_enc_close(OpusMSEncoder *enc)
{
    if (enc) opus_multistream_encoder_destroy(enc);
}

/* libopusdec.c's init: 48 kHz, the given streams and (already FFmpeg-ordered) mapping, the
 * header gain through OPUS_SET_GAIN, phase inversion as by default (applied). */
OpusMSDecoder *copus_dec_open(int channels, int streams, int coupled, const unsigned char *mapping, int gain, char *err, int errlen)
{
    int ret = OPUS_OK;
    OpusMSDecoder *dec = opus_multistream_decoder_create(48000, channels, streams, coupled, mapping, &ret);
    if (!dec) {
        snprintf(err, errlen, "Unable to create decoder: %s", opus_strerror(ret));
        return NULL;
    }
    opus_multistream_decoder_ctl(dec, OPUS_SET_GAIN(gain));
#ifdef OPUS_SET_PHASE_INVERSION_DISABLED_REQUEST
    opus_multistream_decoder_ctl(dec, OPUS_SET_PHASE_INVERSION_DISABLED(0));
#endif
    return dec;
}

int copus_dec_decode(OpusMSDecoder *dec, const unsigned char *data, int32_t len, float *pcm, int frame_size)
{
    return opus_multistream_decode_float(dec, data, len, pcm, frame_size, 0);
}

void copus_dec_reset(OpusMSDecoder *dec)
{
    opus_multistream_decoder_ctl(dec, OPUS_RESET_STATE);
}

void copus_dec_close(OpusMSDecoder *dec)
{
    if (dec) opus_multistream_decoder_destroy(dec);
}

const char *copus_strerror(int err)
{
    return opus_strerror(err);
}
