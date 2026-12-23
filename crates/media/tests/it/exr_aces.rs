//! An OpenEXR file tagged with the ACES primaries (its `chromaticities` attribute) imports in that
//! ACES space, so its linear values are converted from AP0 / AP1 instead of read as Rec. 709;
//! every other file keeps the default interpretation.

use std::io::Cursor;

use effectcraft_media::probe_bytes;
use effectcraft_project::ColorSpace;
use exr::meta::attribute::Chromaticities;
use exr::prelude::*;

fn layer(
    name: Option<&str>,
) -> Layer<
    SpecificChannels<impl Fn(Vec2<usize>) -> (f32, f32, f32, f32) + Sync, (ChannelDescription, ChannelDescription, ChannelDescription, ChannelDescription)>,
> {
    let attrs = name.map_or_else(LayerAttributes::default, LayerAttributes::named);
    Layer::new((4, 4), attrs, Encoding::UNCOMPRESSED, SpecificChannels::rgba(|_| (0.8f32, 0.3, 0.1, 1.0)))
}

/// Red, green, blue and white primaries in CIE xy, as published (written out here, not taken from
/// the app's own table, so an error in that table shows).
const AP0: [[f32; 2]; 4] = [[0.7347, 0.2653], [0.0, 1.0], [0.0001, -0.0770], [0.32168, 0.33767]];
const AP1: [[f32; 2]; 4] = [[0.713, 0.293], [0.165, 0.830], [0.128, 0.044], [0.32168, 0.33767]];
const REC709: [[f32; 2]; 4] = [[0.64, 0.33], [0.30, 0.60], [0.15, 0.06], [0.3127, 0.3290]];
const REC2020: [[f32; 2]; 4] = [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046], [0.3127, 0.3290]];

fn tagged(primaries: Option<[[f32; 2]; 4]>) -> Option<Chromaticities> {
    primaries.map(|p| {
        let [r, g, b, w] = p.map(|[x, y]| Vec2(x, y));
        Chromaticities { red: r, green: g, blue: b, white: w }
    })
}

/// A single-part RGBA file whose header names `primaries` (none when `None`).
fn single(primaries: Option<[[f32; 2]; 4]>) -> Vec<u8> {
    let mut image = Image::from_layer(layer(None));
    image.attributes.chromaticities = tagged(primaries);
    let mut out = Vec::new();
    image.write().to_buffered(Cursor::new(&mut out)).unwrap();
    out
}

/// A single-part file with `extra` AOV channels besides R, G, B and A: more than the streaming
/// reader takes (64), which must not keep its tag from being read.
fn with_aovs(primaries: Option<[[f32; 2]; 4]>, extra: usize) -> Vec<u8> {
    let names = ["R", "G", "B", "A"].map(String::from).into_iter().chain((0..extra).map(|i| format!("aov{i:03}")));
    let channels: Vec<AnyChannel<FlatSamples>> = names.map(|n| AnyChannel::new(n.as_str(), FlatSamples::F32(vec![0.5; 16]))).collect();
    let layer = Layer::new((4, 4), LayerAttributes::default(), Encoding::UNCOMPRESSED, AnyChannels::sort(channels.into()));
    let mut image = Image::from_layer(layer);
    image.attributes.chromaticities = tagged(primaries);
    let mut out = Vec::new();
    image.write().to_buffered(Cursor::new(&mut out)).unwrap();
    out
}

fn profile(bytes: Vec<u8>) -> Option<ColorSpace> {
    let f = probe_bytes("render.exr", bytes.into()).unwrap();
    // A profile read from the file is marked so, which decides its unmanaged handling.
    assert_eq!(f.color_profile_detected, f.color_profile.is_some());
    f.color_profile
}

#[test]
fn exr_tagged_with_aces_primaries_imports_in_that_space() {
    assert_eq!(profile(single(Some(AP0))), Some(ColorSpace::Aces2065), "AP0");
    assert_eq!(profile(single(Some(AP1))), Some(ColorSpace::AcesCg), "AP1");
    // Untagged files (Rec. 709 by the OpenEXR convention) and other primaries keep the default.
    assert_eq!(profile(single(None)), None);
    assert_eq!(profile(single(Some(REC709))), None);
    assert_eq!(profile(single(Some(REC2020))), None);
    // A render with many AOV channels is a single part like any other, whatever its channel count.
    assert_eq!(profile(with_aovs(Some(AP0), 100)), Some(ColorSpace::Aces2065), "AP0 with 104 channels");
    assert_eq!(profile(with_aovs(None, 100)), None);
    // A multi-part file still imports; its tag isn't read yet.
    let mut multi = Image::empty(ImageAttributes::new(IntegerBounds::from_dimensions((4, 4)))).with_layer(layer(Some("left"))).with_layer(layer(Some("right")));
    multi.attributes.chromaticities = tagged(Some(AP0));
    let mut bytes = Vec::new();
    multi.write().to_buffered(Cursor::new(&mut bytes)).unwrap();
    assert_eq!(profile(bytes), None);
}
