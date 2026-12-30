# Fuzz Tests

Captare reads files it didn't make: videos and pictures people open, `.sxcu` files from the
internet, replies of upload servers. These tests give its readers millions of slightly broken
inputs. For any input a reader must give a result or an error: never a panic, a hang, memory
without bounds or, in the C and C++ libraries, an access outside of their memory.

| Targets | What they test |
|---|---|
| `hevc` `av1` `vpx` | libde265 with Captare's patch, threads and AVX2 code; dav1d; libvpx. With AddressSanitizer, also in the C and C++ code |
| `demux` `streams` | The MP4, MOV, Matroska and WebM readers; the MPEG stream, AVI, FLV, Ogg and bare sound readers |
| `pictures` `sound` | A whole file as the player reads it: the container, then the decoder |
| `mpeg12` `mpeg4` `aac` `ac3` `flac` `vorbis` `jpeg2000` | One decoder each |
| `heif` | The color boxes of HEIC and AVIF pictures |
| `sxcu` `syntax` `json_path` `xml_path` `xml_listing` | Custom uploaders, their syntax, and server replies |

## Run Them

On Linux (also in WSL), with clang, CMake, a nightly Rust and cargo-fuzz:

```sh
rustup toolchain install nightly --component rust-src
cargo install cargo-fuzz --locked

fuzz/run.sh                # every target, 60 seconds each
fuzz/run.sh hevc 600       # one target, 600 seconds
fuzz/run.sh check          # only the committed inputs
FUZZ_ARGS="--sanitizer thread --build-std" fuzz/run.sh hevc 600    # looks for data races
```

The **Fuzz Tests** workflow does this every Monday. A failed run has the inputs as a download.

## When One Fails

1. Run it again alone: `cargo +nightly fuzz run <target> fuzz/artifacts/<target>/crash-...`
   (with the same `CC`, `CXX` and `CAPTARE_CODECS_NO_ASM` as in `run.sh`).
2. Make it small: `cargo +nightly fuzz tmin <target> <the file>`.
3. Fix the bug, and put the small file into `fuzz/found/<target>/` with a name that says what it
   did. Every run starts with those.

A bug that could be used to attack someone is reported privately, see
[CONTRIBUTING.md](../CONTRIBUTING.md).

## Samples

The inputs in `seeds` are made from test patterns, tones and made-up uploaders; `jpeg2000` and
`heif` start from the samples of their own tests. The targets for one decoder take packets, which
an example writes from a file:

```sh
cd fuzz
cargo run --example seeds -- video clip.mkv seeds/mpeg4/name 0
```
