//! ShareX's newer image effects, described in one table: the options, the limits and the
//! defaults come from here, the drawing is in captare-image.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::*;

/// The value of an effect's option.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MoreValue {
    Bool(bool),
    Number(f64),
    Text(String),
}

impl MoreValue {
    fn json(&self, kind: &ParamKind) -> serde_json::Value {
        match (self, kind) {
            (MoreValue::Number(n), ParamKind::Int { .. }) => serde_json::json!(n.round() as i64),
            (MoreValue::Number(n), _) => serde_json::json!(n),
            (MoreValue::Bool(b), _) => serde_json::json!(b),
            (MoreValue::Text(t), _) => serde_json::json!(t),
        }
    }

    /// `v` as a value of an option of this kind, within its limits.
    fn of(v: &serde_json::Value, kind: &ParamKind) -> Option<MoreValue> {
        Some(match kind {
            ParamKind::Int { min, max, .. } => MoreValue::Number((v.as_f64()?.round()).clamp(*min as f64, *max as f64)),
            ParamKind::Float { min, max, .. } => MoreValue::Number(v.as_f64()?.clamp(*min, *max)),
            ParamKind::Bool => MoreValue::Bool(v.as_bool()?),
            ParamKind::Color => MoreValue::Text(v.as_str().filter(|s| Rgba::parse(s).is_some())?.into()),
            ParamKind::Choice(all) => MoreValue::Text(v.as_str().filter(|s| all.contains(s))?.into()),
            _ => MoreValue::Text(v.as_str()?.into()),
        })
    }
}

/// One effect of the table.
#[derive(Debug)]
pub struct MoreEffect {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub params: Vec<(ParamInfo, MoreValue)>,
}

impl MoreEffect {
    pub fn all() -> &'static [MoreEffect] {
        static ALL: OnceLock<Vec<MoreEffect>> = OnceLock::new();
        ALL.get_or_init(|| {
            let mut category = "";
            let mut all = Vec::new();
            for line in TABLE.lines().map(str::trim).filter(|l| !l.is_empty()) {
                match line.strip_prefix("# ") {
                    Some(c) => category = c,
                    None => all.push(read(line, category)),
                }
            }
            all
        })
    }

    pub fn find(id: &str) -> Option<&'static MoreEffect> {
        Self::all().iter().find(|e| e.id == id)
    }

    /// The effect with its usual options.
    pub(super) fn usual(&self) -> ImageEffect {
        ImageEffect::More { effect: self.id.into(), values: self.params.iter().map(|(p, v)| (p.key.to_string(), v.clone())).collect() }
    }

    /// The value of an option, the usual one when `values` has none that fits.
    pub fn get(&self, values: &BTreeMap<String, MoreValue>, key: &str) -> Option<serde_json::Value> {
        let (p, usual) = self.params.iter().find(|(p, _)| p.key == key)?;
        let v = values.get(key).and_then(|v| MoreValue::of(&v.json(&p.kind), &p.kind));
        Some(v.as_ref().unwrap_or(usual).json(&p.kind))
    }

    pub(super) fn set(&self, values: &mut BTreeMap<String, MoreValue>, key: &str, v: &serde_json::Value) -> bool {
        let Some(v) = self.params.iter().find(|(p, _)| p.key == key).and_then(|(p, _)| MoreValue::of(v, &p.kind)) else { return false };
        values.insert(key.into(), v);
        true
    }
}

/// "line_spacing" → "Line Spacing".
fn label(key: &str) -> &'static str {
    let words: Vec<String> = key
        .split('_')
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect();
    Box::leak(words.join(" ").into_boxed_str())
}

/// `id|Name|option;option`, each option as `key` and one of: `1..9=5` (a number; `i` before
/// it: a whole one), `+` or `-` (on or off), `#rrggbb` (a color), `{a,b}` (a choice), `p` (a
/// file), `"text`.
fn read(line: &'static str, category: &'static str) -> MoreEffect {
    let mut parts = line.splitn(3, '|');
    let (id, name, options) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let params = options.split(';').filter(|o| !o.is_empty()).map(|o| {
        let (key, what) = o.split_once(' ').expect(o);
        let limits = |t: &str| -> (f64, f64, f64) {
            let (min, rest) = t.split_once("..").expect(o);
            let (max, usual) = rest.split_once('=').expect(o);
            (min.parse().expect(o), max.parse().expect(o), usual.parse().expect(o))
        };
        let (kind, usual) = match what.as_bytes()[0] {
            b'+' => (ParamKind::Bool, MoreValue::Bool(true)),
            b'-' if what.len() == 1 => (ParamKind::Bool, MoreValue::Bool(false)),
            b'#' => (ParamKind::Color, MoreValue::Text(what.into())),
            b'"' => (ParamKind::Text, MoreValue::Text(what[1..].into())),
            b'p' => (ParamKind::Path, MoreValue::Text(String::new())),
            b'{' => {
                let all: Vec<&'static str> = what[1..what.len() - 1].split(',').collect();
                let first = all[0];
                (ParamKind::Choice(Box::leak(all.into_boxed_slice())), MoreValue::Text(first.into()))
            }
            b'i' => {
                let (min, max, usual) = limits(&what[1..]);
                (ParamKind::Int { min: min as i64, max: max as i64, step: 1 }, MoreValue::Number(usual))
            }
            _ => {
                let (min, max, usual) = limits(what);
                (ParamKind::Float { min, max, step: if max - min >= 20.0 { 1.0 } else { 0.1 } }, MoreValue::Number(usual))
            }
        };
        (ParamInfo { key, label: label(key), kind }, usual)
    });
    MoreEffect { id, name, category, params: params.collect() }
}

const TABLE: &str = r##"
# Adjustments
clarity|Clarity|amount -100..100=40
color_balance|Color Balance|shadows_red -100..100=0;shadows_green -100..100=0;shadows_blue -100..100=20;midtones_red -100..100=0;midtones_green -100..100=0;midtones_blue -100..100=0;highlights_red -100..100=20;highlights_green -100..100=0;highlights_blue -100..100=0
cross_process|Cross Process|strength 0..100=100
dehaze|Dehaze|amount -100..100=50
duotone|Duotone|shadow_color #181c4e;midtone_color #b63c84;highlight_color #ffe084;contrast 50..200=110;gamma 0.1..5=1;blend 0..100=100
film_emulation|Film Emulation|preset {classic,warm,cool,faded,cross_processed};strength 0..100=65;grain 0..100=12;fade 0..100=10;contrast 50..150=110
lomo|Lomo|strength 0..100=100
shadows_highlights|Shadows and Highlights|shadows -100..100=40;highlights -100..100=-20
split_toning|Split Toning|shadow_color #283278;highlight_color #c8aa64;strength 0..100=30;balance -100..100=0
# Drawings
confetti|Confetti|count i10..1000=150;min_size i2..40=4;max_size i4..80=12;opacity 0..100=90;background -
fake_cursor|Fake Cursor|count i1..200=1;size 0.5..5=1;random_size -;random_angle -;fill_color #ffffff;border_color #000000
snowflakes|Snowflakes|count i10..500=80;min_size i2..20=3;max_size i4..60=14;opacity 0..100=85;random_angle +;background -
# Filters
ascii_art|ASCII Art|cell_size i4..24=8;contrast 50..200=110;invert -;dark_background +;use_source_color +;character_set "@%#*+=-:. 
anaglyph_3d|Anaglyph 3D|mode {red_cyan,amber_blue,green_magenta};separation_x i-100..100=10;separation_y i-100..100=0;ghost_reduction 0..100=45
anamorphic_lens_flare|Anamorphic Lens Flare|intensity 0..100=60;threshold 0..100=72;length 0..100=55;warmth 0..100=45
anime_speed_lines|Anime Speed Lines|density 10..100=70;strength 0..100=65;focus_radius 0..80=18;center_x 0..100=50;center_y 0..100=50
art_deco_border|Art Deco Border|border_size i20..300=64;background_color #0f0f19;accent_color #d4af37;fan_spacing 30..200=80;fan_rays i3..12=7;inner_lines +
bevel|Bevel|size i1..40=10;strength 0..100=70;light_angle 0..360=225;highlight_color #ffffffd9;shadow_color #000000b0
block_glitch|Block Glitch|block_count i1..240=36;max_width i4..900=200;max_height i2..500=50;displacement i0..500=50;channel_shift i0..64=4;noise 0..100=10
blood_splash|Blood Splash|amount 0..100=52;drip_length 0..100=48;spread 0..100=42;darkness 0..100=58;shine 0..100=30
bloom|Bloom|threshold 0..100=65;soft_knee 0..100=35;radius 1..100=24;intensity 0..200=85
blueprint_drawing|Blueprint Drawing|line_strength 0..100=75;grid_intensity 0..100=30;texture 0..100=25;glow 0..100=35
brick_wall_border|Brick Wall Border|border_size i10..300=56;brick_color #b25a3e;mortar_color #c3bcaf;mortar_thickness 1..20=4;color_variation 0..100=40;bevel_strength 0..100=50
crt|CRT|scanline_strength 0..100=35;channel_shift i0..8=1;noise 0..100=8;vignette 0..100=18
candy_cane_border|Candy Cane Border|border_size i1..200=16;stripe_width 2..60=12;color #dc1414;second_color #ffffff;shine 0..100=50
cartoon_sticker_cutout|Cartoon Sticker Cutout|color_levels i2..20=8;edge_threshold i5..120=32;ink_strength 0..100=85;border_size i0..10=3
celtic_knot_border|Celtic Knot Border|border_size i16..200=52;knot_color #b48c3c;background_color #233719;strand_width 10..80=35;outline +
chain_link_border|Chain Link Border|border_size i16..250=52;wire_color #aaafb4;background_color #232830;cell_size 8..60=20;wire_width 1..8=2.5;shine +
chalk_drawing|Chalk Drawing|detail 0..100=50;roughness 0..100=40;chalk_color #ffffff;board_color #1e3228
chromatic_aberration|Chromatic Aberration|amount 0..40=8;edge_start 0..0.95=0.2;strength 0..100=75
chrome_border|Chrome Border|border_size i4..300=36;color #c8cdd2;reflectivity 0..100=80;bevel_strength 0..100=70;inner_line +;outer_line +
circuit_board_border|Circuit Board Border|border_size i20..300=64;board_color #0c3a20;trace_color #b87333;trace_density 10..100=55;glow +;inner_line +
claymation|Claymation|chunk_size i3..18=8;smoothness 0..100=55;relief 0..100=35;saturation -100..100=20;grain 0..100=30
clouds|Clouds|coverage 0..100=55;scale 0..100=72;height_bias 0..100=62;softness 0..100=64;sunlight 0..100=38
color_halftone|Color Halftone|dot_size i4..30=8
color_splash|Color Splash|hue i0..360=0;tolerance i1..180=30
crimson_border|Crimson Border|border_size i2..60=12;color #990012;glow 0..100=50;inner_line +;outer_line +
crosshatch|Crosshatch|line_spacing i4..24=8;line_thickness 0.5..4=1.2;contrast 50..200=120;layers i1..6=4
crystal_prism|Crystal Prism|facet_size i6..96=24;refraction 0..30=8;dispersion 0..20=4;sparkle 0..100=25
crystal_shards|Crystal Shards|shard_size i6..80=22;jitter 0..100=65;edge_strength 0..100=75;shine 0..100=30
cyanotype|Cyanotype|contrast 50..200=118;texture 0..100=34;stain 0..100=28;grain 0..100=12;vignette 0..100=20
datamosh|Datamosh|direction {horizontal,vertical};amount 0..100=58;corruption 0..100=36;block_size i4..64=12;channel_shift 0..100=25
diamond_pixelate|Diamond Pixelate|size i4..100=16
disposable_camera|Disposable Camera|flash 0..100=55;softness 0..24=2;grain 0..100=24;vignette 0..100=34;warmth 0..100=42
dithering|Dithering|method {floyd_steinberg,atkinson,bayer_4x4,bayer_8x8};palette {black_and_white,gray_4,rgb_8,web_safe,game_boy};strength 0..100=100
dot_matrix|Dot Matrix|cell_size i3..30=8;dot_scale 0.1..1=0.85;use_source_color -;dot_color #141414;paper_color #faf5eb
double_exposure|Double Exposure|blend 0..100=62;offset_x i-500..500=22;offset_y i-500..500=-14;blur 0..30=8;contrast 50..200=112
dream_glow|Dream Glow|radius i1..50=15;opacity 0..100=50
embroidery|Embroidery|stitch_size i4..40=10;color_levels i2..64=16;show_grid +;fabric_color #f0ebdc
engraving|Engraving|line_spacing 2..20=5;angle 0..180=45;line_width 0.5..8=2.5;line_color #141428;paper_color #f5f0e6
etched_glass|Etched Glass|frost 0..100=48;engrave 0..100=68;refraction 0..100=18;shine 0..100=42;fade 0..100=38
fake_hair|Fake Hair|count i1..100=1;length 20..600=180;thickness 0.5..4=1;curliness 0..100=30;color #140f0adc
film_grain|Film Grain|amount i1..100=30;monochrome +
film_strip_frame|Film Strip Frame|border_size i10..120=40;hole_size 20..80=55;frame_color #0f0f0f;side_strips -;scratches +
frost_border|Frost Border|border_size i10..300=55;color #c8e1ff;crystallization 0..100=65;transparency 0..80=25;sparkle +
frosted_glass|Frosted Glass|radius i1..20=5
frosted_glass_ice|Frosted Glass with Ice|distortion 0..30=10;blur 0..100=20;ice_strength 0..100=75;tint 0..100=35
ghost_trail|Ghost Trail|copies i1..8=3;offset_x i-50..50=15;offset_y i-50..50=5;fade 10..90=50
glare|Glare|center_x 0..100=50;center_y 0..100=30;radius 5..100=30;intensity 0..100=80;rays i0..12=6;ray_length 0..100=50;color #ffffff
glitch_shift|Glitch Shift|intensity i1..100=30;bands i2..50=12
golden_border|Golden Border|border_size i5..80=25;bevel_strength 0..100=60;color #d4af37;inner_line +;outer_line +
gradient_fade_border|Gradient Fade Border|border_size i10..300=50;outer_color #0a0a23;middle_color #3c1478;inner_color #b450c8;middle_position 10..90=50;glow +
halation|Halation|threshold 0..100=72;radius 1..100=18;strength 0..150=60;warmth 0..100=70
halftone|Halftone|cell_size i3..24=8;softness 0..100=18;ink_strength 0..100=90;source_blend 0..100=20;angle -45..45=0
heat_haze|Heat Haze|strength 0..100=45;frequency 0..100=40;blur 0..20=1;phase 0..360=6;luminance_influence 0..100=55
heat_map|Heat Map|
hexagonal_pixelate|Hexagonal Pixelate|size i4..100=16
hologram_scan|Hologram Scan|scanline_strength 0..100=45;glitch 0..100=25;channel_shift i0..12=2;glow 0..100=30
holographic_foil|Holographic Foil|intensity 0..100=65;scale 40..300=120;phase 0..360=0;shine 0..100=45;grain 0..100=20
infrared|Infrared|intensity 0..100=68;foliage 0..100=78;sky_darkening 0..100=44;glow 0..100=20;contrast 50..200=118
ink_splatter|Ink Splatter|amount 0..100=55;drip_length 0..100=45;spread 0..100=35;paper_fade 0..100=20
jpeg_artifacts|JPEG Artifacts|compression 0..100=62;block_size i4..32=8;color_bleed 0..100=45;ringing 0..100=28
lava_border|Lava Border|border_size i12..300=56;rock_color #1e1916;lava_color #ff500a;crack_density 10..100=60;glow 10..100=70;sparks +
lens_blur|Lens Blur|radius i1..15=8;threshold 0..100=70;highlight_boost 0..200=85
light_leak|Light Leak|intensity 0..100=50;color #ffa032;position {top_right,top_left,bottom_right,bottom_left}
liquid_glass|Liquid Glass|distortion 0..35=9;refraction 0..100=45;channel_shift i0..8=1;shine 0..100=40;scale 40..220=100
liquid_mercury|Liquid Mercury|reflection 0..100=78;ripple 0..100=42;shine 0..100=82;depth 0..100=65
contour_lines|Contour Lines|levels i2..64=12;line_width 1..10=1.5;line_strength 0..100=65;background_strength 0..100=20;invert -;line_color #000000
marble_border|Marble Border|border_size i2..300=50;color #ebe6dc;vein_color #5a5046;vein_strength 0..100=60;vein_scale 5..100=30;bevel +
matrix_rain|Matrix Rain|cell_size i6..24=12;density 0..100=85;trail_length i3..50=12;glow 0..100=40;source_blend 0..100=22;rain_offset 0..100=0;luminance_influence 0..100=65;character_set "01<>[]{}*+-/=#$%&
minecraft_grass|Minecraft Grass|block_size i4..64=16;grass_rows i1..8=2;dirt_rows i1..16=4;top_edge -;grass_color #59b030;dirt_color #866043
miniature|Miniature|blur_radius i2..40=15;focus_position 10..90=50;focus_size 5..50=20;saturation 0..50=20
mosaic_polygon|Mosaic Polygons|cell_size i8..80=24;shape {hexagon,triangle};border_width 0..6=1;border_opacity 0..100=45;randomness 0..100=18
mosaic_tile_border|Mosaic Tile Border|border_size i12..300=48;tile_size 4..60=14;grout_color #d2cdc3;grout_width 0.5..8=2;color_variation 0..100=70;saturation 0..100=85
nebula|Nebula|intensity 0..100=70;scale 0..100=80;hue_shift -180..180=-15;star_density 0..100=55;star_size 0..200=10;twinkle 0..100=40;vignette 0..100=18
neon_edges|Neon Edges|edge_strength 0.1..6=2.2;threshold i0..255=36;glow_radius 0..40=8;glow 0..250=120;dim 0..100=30;color #00f0ff
neon_border|Neon Border|border_size i10..200=50;color #00ffc8;glow 10..100=75;tube_width 1..20=4;background_color #0a0a12;double_tube -
night_vision|Night Vision|intensity 0..100=78;glow 0..100=42;noise 0..100=18;vignette 0..100=45;scanline_strength 0..100=35
oil_paint|Oil Paint|radius i1..6=3;levels i8..64=24
oil_slick|Oil Slick|intensity 0..100=58;scale 0..100=70;darkness 0..100=45;shine 0..100=60;phase 0..360=0
old_camera_flash|Old Camera Flash|flash 0..100=70;radius 20..100=68;edge_burn 0..100=45;warmth 0..100=35;grain 0..100=20;center_x 0..100=50;center_y 0..100=50
ornate_border|Ornate Border|border_size i10..200=48;frame_color #f5f0dc;ornament_color #a0823c;line_thickness 0.5..6=2;shadow +
palette_map|Palette Map|levels i2..32=6
paper_stencil|Paper Stencil|threshold 0..255=140;feather 0..200=8;edge_strength 0..100=70;dim 0..100=35;invert -;color #000000dc
pencil_sketch|Pencil Sketch|blur_radius i1..24=8;edge_strength 0..160=65;darkness 0..100=70;paper_brightness 40..130=100
perlin_noise|Perlin Noise|scale 1..500=64;octaves i1..8=4;persistence 0..1=0.5;strength 0..100=50;monochrome +
pixel_sorting|Pixel Sorting|direction {vertical,horizontal};metric {brightness,hue};low_threshold 0..100=12;high_threshold 0..100=85;max_length i2..512=120;probability 0..100=85
plasma_arcs|Plasma Arcs|energy 0..100=65;density 0..100=46;glow 0..100=70;turbulence 0..100=52;thickness 0..100=38
pointillism|Pointillism|dot_size i2..24=7;density 10..100=72;jitter 0..100=65;saturation 0..100=20;source_blend 0..100=20
polaroid_frame|Polaroid Frame|border_size i5..100=30;bottom_size i20..200=80;angle -30..30=0;frame_color #faf9f5;shadow_size i0..60=15;caption "
pop_art_grid|Pop Art Grid|color_1 #ff3232;color_2 #32c832;color_3 #3232ff;color_4 #ffc832;strength 0..100=60
radial_rainbow|Radial Rainbow|strength 0..100=50;rotations i1..5=1
rainbow_border|Rainbow Border|border_size i2..300=24;saturation 0..100=100;brightness 0..100=95;hue i0..360=0;glow 0..100=40;inner_line +
rainy_window|Rainy Window|distortion 0..30=8;streaks 0..100=45;mist 0..100=25;droplets 0..100=35
remove_background|Remove Background|sensitivity 0..100=60;center_protection 0..100=65;feather 0..24=4
retro_sunset|Retro Sunset|strength 0..100=50;lines +
riso_print|Riso Print|ink_strength 0..100=70;paper_fade 0..100=25;offset -200..200=3;dot_scale 0..100=18;noise 0..100=35;first_ink #dc4646;second_ink #46c8d2
rope_border|Rope Border|border_size i12..200=40;rope_color #b4915a;background_color #3c2d1e;twist_density 10..100=50;fibers 0..100=55
rust|Rust|corrosion 0..100=58;pitting 0..100=44;streaks 0..100=36;dirt 0..100=26;edge_wear 0..100=52
scanlines|Scanlines|line_spacing i2..20=4;opacity 0..100=50
smoke|Smoke|density 0..100=42;scale 0..100=68;drift -100..100=18;softness 0..100=55;contrast 0..100=48
snowfall|Snowfall and Fog|amount 0..100=55;flake_size 1..14=5;wind -100..100=20;fog 0..100=40;fog_height 10..100=65
sobel_edges|Sobel Edges|strength 0.1..5=1.2;threshold i0..255=20
soft_diffusion|Soft Diffusion|amount 0..100=52;radius 0..30=12;highlight_bloom 0..100=40;fade 0..100=28;warmth 0..100=22
spin_blur|Spin Blur|angle 0..180=20;samples i4..64=24;center_x 0..100=50;center_y 0..100=50
stained_glass_border|Stained Glass Border|border_size i20..300=60;panel_width 10..120=40;lead_width 1..12=3.5;brightness 30..100=75;glow +;inner_line +
stained_glass|Stained Glass|tile_size i6..120=22;irregularity 0..100=55;lead_width 0..12=1.8;lead_opacity 0..100=85;saturation 0..100=20
star_filter|Star Filter|threshold 0..100=74;length 4..80=40;strength 0..100=58;angle 0..360=0;warmth 0..100=48
starfield_border|Starfield Border|border_size i12..300=60;background_color #050512;nebula_color #280a50;star_density 10..100=65;nebula_intensity 0..100=45;bright_stars +
stripe_overlay|Stripe Overlay|width i2..50=10;gap i2..50=10;angle i0..180=45;opacity 0..100=40;color #000000
surface_blur|Surface Blur|radius i1..8=3;threshold i1..100=24
tv_static|TV Static|amount 0..100=40
thermal_vision|Thermal Vision|levels i3..16=8;contrast 50..200=135;glow 0..100=28;blend 0..100=100;invert -
tilt_shift|Tilt Shift|mode {linear,radial};blur_radius 0..30=12;focus_size 5..90=30;center_x 0..100=50;center_y 0..100=50;falloff 1..60=24;saturation 0..100=35
triangle_pixelate|Triangle Pixelate|size i8..100=24
vhs_tape|VHS Tape|distortion 0..100=55;noise 0..100=28;color_bleed 0..100=30;tracking 0..100=24;scanline_strength 0..100=48
vintage_print|Vintage Print|sepia 0..100=65;fade 0..100=30;grain 0..100=25;scratches 0..100=25;dust 0..100=20
voronoi_mosaic|Voronoi Mosaic|cells i10..2000=300;edges +;edge_width 0.5..5=1;edge_color #000000
watercolor_border|Watercolor Border|border_size i10..300=60;color #b9a082;roughness 0..100=65;bleed 0..100=40;opacity 10..100=90
watercolor|Watercolor|radius i2..10=4;saturation 0..100=20;source_blend 0..100=18
wet_plate|Wet Plate Photo|contrast 50..200=132;stain 0..100=34;scratches 0..100=24;silvering 0..100=36;vignette 0..100=58
wind_streaks|Wind Streaks|length i5..100=30;threshold i100..254=200;opacity 0..100=40;direction {right,left}
woodcut|Woodcut Print|threshold 0..100=50;edge_strength 0..100=60;grain 0..100=30;ink_color #0f0a05;paper_color #ebe1c8
wooden_frame|Wooden Frame|border_size i2..300=48;grain 0..100=60;bevel_strength 0..100=65;color #8b5e3c
x_ray|X-Ray|contrast 0..100=70;glow 0..100=60;edge_strength 0..100=68;scanline_strength 0..100=40;noise 0..100=14
zigzag_border|Zigzag Border|border_size i8..200=36;tooth_height 5..80=40;tooth_width 4..80=24;color #282832;accent_color #dcb43c;accent_stripe +
zoom_blur|Zoom Blur|strength 0..100=35;samples i4..64=24;center_x 0..100=50;center_y 0..100=50
# Manipulations
cylinder_wrap|Cylinder Wrap|direction {vertical,horizontal};curvature 0..100=65;shading 0..100=35
displacement_map|Displacement Map|map p;amount_x -200..200=20;amount_y -200..200=20
fisheye|Fisheye|strength 0..100=58;radius 1..100=100;center_x 0..100=50;center_y 0..100=50
fold_crease|Fold Creases|direction {vertical,horizontal};folds i1..10=3;depth 0..100=30;shading 0..100=40
glass_sphere|Glass Sphere|radius 10..100=50
kaleidoscope|Kaleidoscope|segments i2..24=8;angle 0..360=0;zoom 20..300=100;center_x 0..100=50;center_y 0..100=50
liquify|Liquify|angle 0..360=0;distance -200..200=40;radius 1..100=25;smudge 0..100=35;center_x 0..100=50;center_y 0..100=50
mirror_tiles|Mirror Tiles|columns i1..16=3;rows i1..16=3;mirror_columns +;mirror_rows +
page_curl|Page Curl|corner {bottom_right,bottom_left,top_right,top_left};size 5..80=28;shading 0..100=60;back_color #f8f4ec
perspective_warp|Perspective Warp|top_left_x i-500..500=0;top_left_y i-500..500=0;top_right_x i-500..500=-40;top_right_y i-500..500=30;bottom_right_x i-500..500=-40;bottom_right_y i-500..500=-30;bottom_left_x i-500..500=0;bottom_left_y i-500..500=0
pinch_bulge|Pinch and Bulge|strength -100..100=35;radius 1..100=50;center_x 0..100=50;center_y 0..100=50
polar_warp|Polar Warp|mode {to_polar,from_polar};angle -360..360=0;scale 20..200=100;center_x 0..100=50;center_y 0..100=50
ripple|Ripple|amplitude 0..80=12;wavelength 4..400=32;phase -360..360=0;center_x 0..100=50;center_y 0..100=50
rotate_3d_box|3D Box|depth 0..500=50;rotate_x -180..180=15;rotate_y -180..180=-25;rotate_z -180..180=0
rotate_3d|Rotate 3D|rotate_x -180..180=15;rotate_y -180..180=-25;rotate_z -180..180=0;auto_resize +
symmetry|Symmetry|direction {left_to_right,right_to_left,top_to_bottom,bottom_to_top}
tile_repeat|Tile Repeat|columns i2..10=3;rows i2..10=3
tile_shuffle|Tile Shuffle|columns i2..20=4;rows i2..20=4;gap 0..10=0;gap_color #000000
twirl|Twirl|angle -360..360=90;radius 1..100=50;center_x 0..100=50;center_y 0..100=50
wave|Wave|amplitude i1..100=20;wavelength i10..500=100;direction {horizontal,vertical}
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sound() {
        let all = MoreEffect::all();
        assert!(all.len() > 140, "{}", all.len());
        for (i, e) in all.iter().enumerate() {
            assert!(all[..i].iter().all(|o| o.id != e.id && o.name != e.name), "{} twice", e.id);
            assert!(!e.name.is_empty() && !e.category.is_empty());
            for (j, (p, usual)) in e.params.iter().enumerate() {
                assert!(e.params[..j].iter().all(|(o, _)| o.key != p.key), "{}: {} twice", e.id, p.key);
                assert!(!["type", "effect", "enabled"].contains(&p.key), "{}: {}", e.id, p.key);
                assert_eq!(MoreValue::of(&usual.json(&p.kind), &p.kind).as_ref(), Some(usual), "{}: {} is out of its own limits", e.id, p.key);
            }
        }
    }

    #[test]
    fn values_are_kept_and_limited() {
        let mut e = MoreEffect::find("crosshatch").unwrap().usual();
        assert!(e.set_param("line_spacing", serde_json::json!(500)) && !e.set_param("nothing", serde_json::json!(1)) && !e.set_param("layers", serde_json::json!("x")));
        assert_eq!(e.get_param("line_spacing"), serde_json::json!(24));
        let text = serde_json::to_string(&e).unwrap();
        assert_eq!(serde_json::from_str::<ImageEffect>(&text).unwrap(), e, "{text}");
        // An option missing from a file has its usual value; an effect from a newer version stays as it is.
        let old: ImageEffect = serde_json::from_str(r#"{"type":"more","effect":"crosshatch"}"#).unwrap();
        assert_eq!(old.get_param("line_spacing"), serde_json::json!(8));
        let newer = r#"{"type":"more","effect":"from_the_future","x":1.0}"#;
        assert_eq!(serde_json::to_string(&serde_json::from_str::<ImageEffect>(newer).unwrap()).unwrap(), newer);
    }
}
