use super::*;
use kurbo::Shape as _;

const BASIC: &[u8] = include_bytes!("../tests/fixtures/basic-shapes.svg");
const PATHS: &[u8] = include_bytes!("../tests/fixtures/paths-gradients.svg");

fn px(img: &effectcraft_raster::Image, x: u32, y: u32) -> [f32; 4] {
    img.data[img.idx(x, y)]
}

fn near(a: [f32; 4], b: [f32; 4], tol: f32) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() <= tol)
}

#[test]
fn gradient_stop_lookup_handles_duplicate_offsets() {
    use crate::raster::eval_stops;
    let stops = [(0.0, [0.0, 0.0, 0.0, 1.0]), (0.5, [1.0, 0.0, 0.0, 1.0]), (0.5, [0.0, 1.0, 0.0, 1.0]), (1.0, [0.0, 0.0, 1.0, 1.0])];
    assert_eq!(eval_stops(&stops, 0.5), [1.0, 0.0, 0.0, 1.0]);
    assert!(near(eval_stops(&stops, 0.5001), [0.0, 1.0, 0.0, 1.0], 3e-4));
    assert_eq!(eval_stops(&stops, 0.75), [0.0, 0.5, 0.5, 1.0]);
}

#[test]
fn raster_surface_budget_rejects_oversized_destination_before_allocation() {
    let doc = parse(br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#).unwrap();
    // 16,384² RGBA-f32 pixels exceed the bounded destination-surface budget; no giant
    // allocation should be attempted and the caller receives an empty image.
    let img = rasterize(&doc, 16_384, 16_384, 1.0);
    assert!(img.data.is_empty());
    assert_eq!((img.width, img.height), (0, 0));
    assert!(matches!(try_rasterize(&doc, 16_384, 16_384, 1.0), Err(RasterError::SurfaceLimit(_))), "the refusal is reported, not silent");
}

/// Pattern fills and strokes repeat from the tile origin.
#[test]
fn static_pattern_fill_and_stroke_repeat_with_tile_origin() {
    let doc = parse(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4">
            <defs><pattern id="p" patternUnits="userSpaceOnUse" x="1" width="2" height="2">
                <rect x="1" width="1" height="2" fill="red"/>
                <rect x="2" width="1" height="2" fill="blue"/>
            </pattern></defs>
            <rect id="filled" width="8" height="4" fill="url(#p)"/>
            <path d="M0 3 H8" fill="none" stroke="url(#p)" stroke-width="2"/>
        </svg>"#,
    )
    .unwrap();
    let shapes = doc.flatten();
    assert!(matches!(shapes[0].2.fill.as_ref(), Some(Paint::Pattern(_))));
    assert!(matches!(shapes[1].2.stroke.as_ref().map(|s| &s.paint), Some(Paint::Pattern(_))));

    let img = rasterize(&doc, 8, 4, 1.0);
    // The tile occupies [1, 3): blue wraps into x=0, red starts at x=1.
    assert!(near(px(&img, 0, 1), [0.0, 0.0, 1.0, 1.0], 1e-3));
    assert!(near(px(&img, 1, 1), [1.0, 0.0, 0.0, 1.0], 1e-3));
    assert!(near(px(&img, 2, 1), [0.0, 0.0, 1.0, 1.0], 1e-3));
    // The same pattern server paints the stroke.
    assert!(near(px(&img, 1, 2), [1.0, 0.0, 0.0, 1.0], 1e-3));
}

/// objectBoundingBox pattern units map tile and content coordinates to the shape's box.
#[test]
fn object_bounding_box_pattern_units_map_tile_and_content_coordinates() {
    let doc = parse(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="8">
            <defs><pattern id="p" patternUnits="objectBoundingBox" width="0.5" height="1" patternContentUnits="objectBoundingBox">
                <rect width="25%" height="100%" fill="green"/>
            </pattern></defs>
            <rect x="10" y="2" width="8" height="4" fill="url(#p)" stroke="url(#p)" stroke-width="1"/>
        </svg>"#,
    )
    .unwrap();
    let shapes = doc.flatten();
    assert!(matches!(shapes[0].2.fill.as_ref(), Some(Paint::Pattern(_))));
    assert!(matches!(shapes[0].2.stroke.as_ref().map(|stroke| &stroke.paint), Some(Paint::Pattern(_))));
    let img = rasterize(&doc, 20, 8, 1.0);
    assert!(near(px(&img, 10, 3), [0.0, 128.0 / 255.0, 0.0, 1.0], 1e-3));
    assert_eq!(px(&img, 12, 3)[3], 0.0);
    assert!(near(px(&img, 14, 3), [0.0, 128.0 / 255.0, 0.0, 1.0], 1e-3));
    assert_eq!(px(&img, 16, 3)[3], 0.0);
}

/// patternTransform scales tile spacing and content together.
#[test]
fn pattern_transform_scales_tile_spacing_and_its_content_together() {
    let doc = parse(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="2">
            <defs><pattern id="p" patternUnits="userSpaceOnUse" width="2" height="2" patternTransform="scale(2)">
                <rect width="1" height="2" fill="red"/>
            </pattern></defs>
            <rect width="8" height="2" fill="url(#p)"/>
        </svg>"#,
    )
    .unwrap();
    let img = rasterize(&doc, 8, 2, 1.0);
    assert!(near(px(&img, 0, 0), [1.0, 0.0, 0.0, 1.0], 1e-3));
    assert!(near(px(&img, 1, 0), [1.0, 0.0, 0.0, 1.0], 1e-3));
    assert_eq!(px(&img, 2, 0)[3], 0.0);
    assert_eq!(px(&img, 3, 0)[3], 0.0);
    assert!(near(px(&img, 4, 0), [1.0, 0.0, 0.0, 1.0], 1e-3));
}

/// A pattern href inherits units and content, and plain `href` wins over `xlink:href`.
#[test]
fn pattern_href_inherits_units_and_content_and_prefers_plain_href() {
    let doc = parse(
        br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="8" height="2">
            <defs>
                <pattern id="base" patternUnits="userSpaceOnUse" width="2" height="2">
                    <rect width="1" height="2" fill="red"/>
                </pattern>
                <pattern id="other" patternUnits="userSpaceOnUse" width="2" height="2">
                    <rect width="2" height="2" fill="blue"/>
                </pattern>
                <pattern id="derived" href="#base" xlink:href="#other"/>
                <pattern id="xlink-derived" xlink:href="#base"/>
            </defs>
            <rect width="8" height="2" fill="url(#derived)"/>
            <rect x="8" width="8" height="2" fill="url(#xlink-derived)"/>
        </svg>"##,
    )
    .unwrap();
    let img = rasterize(&doc, 16, 2, 1.0);
    assert!(near(px(&img, 0, 0), [1.0, 0.0, 0.0, 1.0], 1e-3));
    assert_eq!(px(&img, 1, 0)[3], 0.0);
    assert!(near(px(&img, 2, 0), [1.0, 0.0, 0.0, 1.0], 1e-3));
    assert!(near(px(&img, 8, 0), [1.0, 0.0, 0.0, 1.0], 1e-3));
    assert_eq!(px(&img, 9, 0)[3], 0.0);
}

/// Pattern content inherits styles from the pattern's ancestors.
#[test]
fn pattern_content_inherits_styles_from_its_ancestors() {
    let doc = parse(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2" fill="red">
            <defs><pattern id="p" patternUnits="userSpaceOnUse" width="2" height="2">
                <rect width="2" height="2"/>
            </pattern></defs>
            <rect width="2" height="2" fill="url(#p) blue"/>
        </svg>"#,
    )
    .unwrap();
    let img = rasterize(&doc, 2, 2, 1.0);
    assert!(near(px(&img, 0, 0), [1.0, 0.0, 0.0, 1.0], 1e-3));
}

/// Content reached through `href` inherits styles from the pattern that owns it, not the referrer.
#[test]
fn pattern_href_content_inherits_styles_from_the_owning_pattern() {
    let doc = parse(
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2">
            <defs>
                <g fill="red"><pattern id="base" patternUnits="userSpaceOnUse" width="2" height="2">
                    <rect width="2" height="2"/>
                </pattern></g>
                <pattern id="derived" href="#base"/>
            </defs>
            <rect width="2" height="2" fill="url(#derived)"/>
        </svg>"##,
    )
    .unwrap();
    let img = rasterize(&doc, 2, 2, 1.0);
    assert!(near(px(&img, 0, 0), [1.0, 0.0, 0.0, 1.0], 1e-3));
}

/// Descriptive children (title, desc) do not count as inheritable pattern content.
#[test]
fn pattern_href_ignores_descriptive_children_when_inheriting_content() {
    let doc = parse(
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2">
            <defs>
                <pattern id="base" patternUnits="userSpaceOnUse" width="2" height="2">
                    <rect width="2" height="2" fill="red"/>
                </pattern>
                <pattern id="derived" href="#base">
                    <title>Documentation only</title>
                    <desc>Still documentation only</desc>
                    <metadata><author>Test</author></metadata>
                </pattern>
            </defs>
            <rect width="2" height="2" fill="url(#derived)"/>
        </svg>"##,
    )
    .unwrap();
    let img = rasterize(&doc, 2, 2, 1.0);
    assert!(near(px(&img, 0, 0), [1.0, 0.0, 0.0, 1.0], 1e-3));
}

/// The pattern cache is shared for equal viewports but split for different percentage-sized ones.
#[test]
fn cached_patterns_reuse_same_viewport_but_separate_percentage_sized_viewports() {
    let doc = parse(
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="10" viewBox="0 0 120 10">
            <defs><pattern id="p" patternUnits="userSpaceOnUse" width="50%" height="100%">
                <rect width="4" height="100%" fill="red"/>
            </pattern></defs>
            <svg width="40" height="10" viewBox="0 0 40 10">
                <rect id="small-one" width="20" height="10" fill="url(#p) blue"/>
                <rect id="small-two" x="20" width="20" height="10" fill="url(#p) green"/>
            </svg>
            <svg x="40" width="80" height="10" viewBox="0 0 80 10">
                <rect id="large" width="80" height="10" fill="url(#p) yellow"/>
            </svg>
        </svg>"##,
    )
    .unwrap();
    let shapes = doc.flatten();
    let Some((_, _, small_one)) = shapes.iter().find(|(_, _, shape)| shape.name == "small-one") else { panic!("small-one expected") };
    let Some(Paint::Pattern(small_one)) = small_one.fill.as_ref() else { panic!("small-one pattern expected") };
    let Some((_, _, small_two)) = shapes.iter().find(|(_, _, shape)| shape.name == "small-two") else { panic!("small-two expected") };
    let Some(Paint::Pattern(small_two)) = small_two.fill.as_ref() else { panic!("small-two pattern expected") };
    let Some((_, _, large)) = shapes.iter().find(|(_, _, shape)| shape.name == "large") else { panic!("large expected") };
    let Some(Paint::Pattern(large)) = large.fill.as_ref() else { panic!("large pattern expected") };
    assert_eq!(small_one.width, 20.0);
    assert_eq!(small_two.width, 20.0);
    assert_eq!(large.width, 40.0);
    assert_eq!(small_one.fallback, Some([0.0, 0.0, 1.0, 1.0]));
    assert_eq!(small_two.fallback, Some([0.0, 128.0 / 255.0, 0.0, 1.0]));
    assert_eq!(large.fallback, Some([1.0, 1.0, 0.0, 1.0]));
    assert!(std::sync::Arc::ptr_eq(&small_one.content, &small_two.content));
    assert!(!std::sync::Arc::ptr_eq(&small_one.content, &large.content));

    let img = rasterize(&doc, 120, 10, 1.0);
    for x in [1, 21, 41, 81] {
        assert!(near(px(&img, x, 5), [1.0, 0.0, 0.0, 1.0], 1e-3), "x={x}");
    }
    for x in [5, 25, 45, 85] {
        assert_eq!(px(&img, x, 5)[3], 0.0, "x={x}");
    }
}

/// Different symbol viewports use distinct pattern cache entries for percentage sizes.
#[test]
fn symbol_viewports_select_distinct_percentage_sized_pattern_cache_entries() {
    let doc = parse(
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="10">
            <defs>
                <pattern id="p" patternUnits="userSpaceOnUse" width="50%" height="100%">
                    <rect width="4" height="100%" fill="red"/>
                </pattern>
                <symbol id="small-symbol" viewBox="0 0 20 10">
                    <rect id="small-symbol-shape" width="20" height="10" fill="url(#p) blue"/>
                </symbol>
                <symbol id="large-symbol" viewBox="0 0 40 10">
                    <rect id="large-symbol-shape" width="40" height="10" fill="url(#p) green"/>
                </symbol>
            </defs>
            <use href="#small-symbol" width="20" height="10"/>
            <use href="#large-symbol" x="20" width="40" height="10"/>
        </svg>"##,
    )
    .unwrap();
    let shapes = doc.flatten();
    let Some((_, _, small)) = shapes.iter().find(|(_, _, shape)| shape.name == "small-symbol-shape") else { panic!("small symbol shape expected") };
    let Some(Paint::Pattern(small)) = small.fill.as_ref() else { panic!("small symbol pattern expected") };
    let Some((_, _, large)) = shapes.iter().find(|(_, _, shape)| shape.name == "large-symbol-shape") else { panic!("large symbol shape expected") };
    let Some(Paint::Pattern(large)) = large.fill.as_ref() else { panic!("large symbol pattern expected") };
    assert_eq!(small.width, 10.0);
    assert_eq!(large.width, 20.0);

    let img = rasterize(&doc, 60, 10, 1.0);
    assert!(near(px(&img, 1, 5), [1.0, 0.0, 0.0, 1.0], 1e-3));
    assert_eq!(px(&img, 5, 5)[3], 0.0);
    assert!(near(px(&img, 21, 5), [1.0, 0.0, 0.0, 1.0], 1e-3));
    assert_eq!(px(&img, 25, 5)[3], 0.0);
    assert!(near(px(&img, 41, 5), [1.0, 0.0, 0.0, 1.0], 1e-3));
}

/// Bare `url()` and href values without `#` do not resolve to local pattern ids.
#[test]
fn bare_urls_and_hrefs_do_not_resolve_as_local_pattern_ids() {
    let doc = parse(
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="6" height="2">
            <defs>
                <pattern id="target" patternUnits="userSpaceOnUse" width="2" height="2">
                    <rect width="2" height="2" fill="red"/>
                </pattern>
                <pattern id="bare-href" href="target" width="2" height="2"/>
            </defs>
            <rect width="2" height="2" fill="url(target) blue"/>
            <rect x="2" width="2" height="2" fill="url(#bare-href) green"/>
            <rect x="4" width="2" height="2" fill="url(#target)"/>
        </svg>"##,
    )
    .unwrap();
    let shapes = doc.flatten();
    assert_eq!(shapes[0].2.fill, Some(Paint::Color([0.0, 0.0, 1.0])));
    assert_eq!(shapes[1].2.fill, Some(Paint::Color([0.0, 128.0 / 255.0, 0.0])));
    assert!(matches!(shapes[2].2.fill.as_ref(), Some(Paint::Pattern(_))));
    let img = rasterize(&doc, 6, 2, 1.0);
    assert!(near(px(&img, 0, 0), [0.0, 0.0, 1.0, 1.0], 1e-3));
    assert!(near(px(&img, 2, 0), [0.0, 128.0 / 255.0, 0.0, 1.0], 1e-3));
    assert!(near(px(&img, 4, 0), [1.0, 0.0, 0.0, 1.0], 1e-3));
}

/// A valid but empty pattern paints nothing rather than its fallback.
#[test]
fn empty_valid_pattern_is_transparent_instead_of_using_its_fallback() {
    let doc = parse(
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2">
            <defs><pattern id="empty" patternUnits="userSpaceOnUse" width="2" height="2"/></defs>
            <rect width="4" height="2" fill="url(#empty) red"/>
        </svg>"##,
    )
    .unwrap();
    let Some(Paint::Pattern(pattern)) = doc.flatten()[0].2.fill.as_ref() else { panic!("valid pattern expected") };
    assert_eq!(pattern.fallback, Some([1.0, 0.0, 0.0, 1.0]));
    let img = rasterize(&doc, 4, 2, 1.0);
    assert_eq!(px(&img, 0, 0)[3], 0.0);
    assert_eq!(px(&img, 3, 0)[3], 0.0);
}

/// Pattern content attribute work stays bounded across many distinct viewports.
#[test]
fn pattern_content_attribute_work_is_bounded_across_distinct_viewports() {
    let large_attribute = "x".repeat(2 * 1024 * 1024);
    let shapes: String = (0..12)
        .map(|index| format!(r##"<svg x="{index}" width="1" height="1" viewBox="0 0 {} 1"><rect width="1" height="1" fill="url(#p)"/></svg>"##, index + 1))
        .collect();
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="1"><defs>
            <pattern id="p" data-repeat="{large_attribute}" patternUnits="userSpaceOnUse" width="50%" height="100%">
                <rect width="1" height="1" fill="red"/>
            </pattern></defs>{shapes}</svg>"##
    );
    let error = parse(svg.as_bytes()).unwrap_err();
    assert!(error.to_string().contains("<pattern> references scans more than"), "{error}");
}

/// Exceeding the pattern href depth limit uses the paint fallback.
#[test]
fn pattern_href_depth_limit_uses_paint_fallback() {
    let patterns: String = (0..=16)
        .map(|index| {
            if index == 16 {
                format!(r#"<pattern id="p{index}" patternUnits="userSpaceOnUse" width="1" height="1"/>"#)
            } else {
                format!(r##"<pattern id="p{index}" href="#p{}"/>"##, index + 1)
            }
        })
        .collect();
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><defs>{patterns}</defs><rect width="1" height="1" fill="url(#p0) blue"/></svg>"##
    );
    let doc = parse(svg.as_bytes()).unwrap();
    assert_eq!(doc.flatten()[0].2.fill, Some(Paint::Color([0.0, 0.0, 1.0])));
}

/// Ancestor attribute work for patterns stays bounded across many distinct viewports.
#[test]
fn pattern_ancestor_attribute_work_is_bounded_across_distinct_viewports() {
    let large_attribute = "x".repeat(2 * 1024 * 1024);
    let shapes: String = (0..12)
        .map(|index| format!(r##"<svg x="{index}" width="1" height="1" viewBox="0 0 {} 1"><rect width="1" height="1" fill="url(#p)"/></svg>"##, index + 1))
        .collect();
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="1"><defs data-repeat="{large_attribute}">
            <pattern id="p" patternUnits="userSpaceOnUse" width="50%" height="100%">
                <rect width="1" height="1" fill="red"/>
            </pattern></defs>{shapes}</svg>"##
    );
    let error = parse(svg.as_bytes()).unwrap_err();
    assert!(error.to_string().contains("<pattern> references scans more than"), "{error}");
}

/// Pattern tile alpha composites as premultiplied color.
#[test]
fn pattern_tile_alpha_composites_as_premultiplied_color() {
    let doc = parse(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2">
            <defs><pattern id="p" patternUnits="userSpaceOnUse" width="1" height="1">
                <rect width="1" height="1" fill="red" fill-opacity="0.5"/>
            </pattern></defs>
            <rect width="2" height="2" fill="url(#p)"/>
        </svg>"#,
    )
    .unwrap();
    let img = rasterize(&doc, 2, 2, 1.0);
    assert!(near(px(&img, 0, 0), [0.5, 0.0, 0.0, 0.5], 1e-3));
    assert!(near(px(&img, 1, 1), [0.5, 0.0, 0.0, 0.5], 1e-3));
}

/// An oversized pattern tile uses the fallback without allocating it.
#[test]
fn oversized_pattern_tile_falls_back_without_allocating() {
    let doc = parse(
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1">
            <defs><pattern id="huge" patternUnits="userSpaceOnUse" width="1e300" height="1e300">
                <rect width="1" height="1" fill="red"/>
            </pattern></defs>
            <rect width="1" height="1" fill="url(#huge) gold"/>
        </svg>"##,
    )
    .unwrap();
    let img = rasterize(&doc, 1, 1, 1.0);
    assert!(near(px(&img, 0, 0), [1.0, 215.0 / 255.0, 0.0, 1.0], 1e-3));
}

/// Invalid or cyclic patterns use the paint fallback without being expanded.
#[test]
fn invalid_or_cyclic_pattern_uses_paint_fallback_without_expanding() {
    let doc = parse(
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="2">
            <defs>
                <pattern id="bad" width="0" height="1"/>
                <pattern id="viewbox" width="1" height="1" viewBox="0 0 1 1"/>
                <pattern id="collapsed" patternUnits="userSpaceOnUse" width="1" height="1" patternTransform="scale(0)"/>
                <pattern id="a" href="#b"/>
                <pattern id="b" href="#a"/>
                <pattern id="self" href="#self"/>
            </defs>
            <rect width="2" height="2" fill="url(#bad) blue"/>
            <rect x="2" width="2" height="2" fill="url(#viewbox) red"/>
            <rect x="4" width="2" height="2" fill="url(#collapsed) yellow"/>
            <rect x="6" width="2" height="2" fill="url(#a) green"/>
            <rect x="8" width="2" height="2" fill="url(#self) cyan"/>
        </svg>"##,
    )
    .unwrap();
    let shapes = doc.flatten();
    assert_eq!(shapes[0].2.fill, Some(Paint::Color([0.0, 0.0, 1.0])));
    assert_eq!(shapes[1].2.fill, Some(Paint::Color([1.0, 0.0, 0.0])));
    assert_eq!(shapes[2].2.fill, Some(Paint::Color([1.0, 1.0, 0.0])));
    assert_eq!(shapes[3].2.fill, Some(Paint::Color([0.0, 128.0 / 255.0, 0.0])));
    assert_eq!(shapes[4].2.fill, Some(Paint::Color([0.0, 1.0, 1.0])));
    let img = rasterize(&doc, 10, 2, 1.0);
    assert!(near(px(&img, 0, 0), [0.0, 0.0, 1.0, 1.0], 1e-3));
    assert!(near(px(&img, 3, 0), [1.0, 0.0, 0.0, 1.0], 1e-3));
    assert!(near(px(&img, 5, 0), [1.0, 1.0, 0.0, 1.0], 1e-3));
    assert!(near(px(&img, 7, 0), [0.0, 128.0 / 255.0, 0.0, 1.0], 1e-3));
    assert!(near(px(&img, 9, 0), [0.0, 1.0, 1.0, 1.0], 1e-3));
}

/// A one-pixel pattern tiles a large rectangle from a single surface.
#[test]
fn one_pixel_pattern_tiles_a_large_rectangle_from_one_surface() {
    let doc = parse(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024">
            <defs><pattern id="p" patternUnits="userSpaceOnUse" width="1" height="1">
                <rect width="1" height="1" fill="red"/>
            </pattern></defs>
            <rect width="1024" height="1024" fill="url(#p)"/>
        </svg>"#,
    )
    .unwrap();
    let img = rasterize(&doc, 1024, 1024, 1.0);
    assert_eq!((img.width, img.height), (1024, 1024));
    for (x, y) in [(0, 0), (511, 511), (1023, 1023)] {
        assert!(near(px(&img, x, y), [1.0, 0.0, 0.0, 1.0], 1e-3), "({x}, {y})");
    }
}

#[test]
fn basic_shapes_structure() {
    let d = parse(BASIC).unwrap();
    assert_eq!((d.width, d.height), (200.0, 100.0));
    assert_eq!(d.pixel_size(), (200, 100));
    // viewBox 400×200 into 200×100.
    assert!((d.root.transform.as_coeffs()[0] - 0.5).abs() < 1e-12);
    let shapes = d.flatten();
    assert_eq!(shapes.len(), 6);
    let (m, o, s) = shapes[1];
    assert_eq!(s.name, "box");
    assert!(matches!(s.geom, Geom::Rect { w, h, rx, .. } if w == 120.0 && h == 80.0 && rx == 12.0));
    assert!((o - 0.8).abs() < 1e-12);
    // translate(20 20) then the viewBox scale.
    let p = m * kurbo::Point::new(10.0, 10.0);
    assert!((p.x - 15.0).abs() < 1e-9 && (p.y - 15.0).abs() < 1e-9);
    let st = s.stroke.as_ref().unwrap();
    assert_eq!(st.width, 6.0);
    assert_eq!(st.paint, Paint::Color([1.0, 1.0, 1.0]));
    assert!(matches!(shapes[2].2.geom, Geom::Ellipse { rx, ry, .. } if rx == 30.0 && ry == 30.0));
    assert_eq!(shapes[3].2.fill_opacity, 0.75);
    assert!(shapes[4].2.fill.is_none());
    assert_eq!(shapes[4].2.stroke.as_ref().unwrap().join, Join::Round);
    assert_eq!(shapes[5].2.stroke.as_ref().unwrap().cap, Cap::Round);
}

#[test]
fn basic_shapes_raster() {
    let d = parse(BASIC).unwrap();
    let img = rasterize(&d, 200, 100, 1.0);
    let bg = [0x20 as f32 / 255.0, 0x28 as f32 / 255.0, 0x30 as f32 / 255.0, 1.0];
    assert!(near(px(&img, 2, 2), bg, 1e-3));
    // Inside the box: tomato at group opacity 0.8 over the background.
    let tomato = [1.0, 99.0 / 255.0, 71.0 / 255.0];
    let want = [0, 1, 2].map(|i| tomato[i] * 0.8 + bg[i] * 0.2);
    let got = px(&img, 45, 35);
    assert!(near(got, [want[0], want[1], want[2], 1.0], 2e-3), "{got:?} vs {want:?}");
    // Scaled ×2: the same point lands at double the coordinates, edges stay sharp.
    let big = rasterize(&d, 400, 200, 2.0);
    assert!(near(px(&big, 90, 70), got, 2e-3));
}

#[test]
fn paths_gradients_css_use() {
    let d = parse(PATHS).unwrap();
    assert_eq!(d.pixel_size(), (160, 120));
    let shapes = d.flatten();
    assert_eq!(shapes.len(), 6, "{:?}", shapes.iter().map(|s| &s.2.name).collect::<Vec<_>>());
    // CSS class → gradient fill.
    let Some(Paint::Gradient(g)) = &shapes[0].2.fill else { panic!("gradient expected") };
    assert!(g.bbox_units);
    assert_eq!(g.stops.len(), 2);
    assert_eq!(shapes[1].2.fill_rule, FillRule::EvenOdd);
    // #wave: id selector beats nothing; stroke from CSS.
    assert!(shapes[2].2.fill.is_none());
    assert_eq!(shapes[2].2.stroke.as_ref().unwrap().width, 5.0);
    // use → the referenced path with the use's fill, translated.
    assert_eq!(shapes[4].2.fill, Some(Paint::Color([128.0 / 255.0, 0.0, 128.0 / 255.0])));
    let p = shapes[4].0 * kurbo::Point::new(0.0, 0.0);
    assert!((p.x - 100.0).abs() < 1e-9 && (p.y - 110.0).abs() < 1e-9);
    assert_eq!(shapes[5].2.stroke.as_ref().unwrap().dash, Some((vec![4.0, 2.0], 0.0)));

    let img = rasterize(&d, 160, 120, 1.0);
    // Vertical gradient: yellow at the top, red at the bottom.
    let top = px(&img, 40, 11);
    let bottom = px(&img, 40, 48);
    assert!(top[1] > 0.7 && bottom[1] < 0.3, "{top:?} {bottom:?}");
    // Even-odd hole.
    assert_eq!(px(&img, 120, 35)[3], 0.0);
    assert!(px(&img, 95, 15)[3] > 0.99);
    // Radial gradient: white centre.
    let c = px(&img, 40, 90);
    assert!(c[0] > 0.9 && c[3] > 0.9, "{c:?}");
}

/// Repeated gradient paints share one cached stop list.
#[test]
fn repeated_gradient_paints_share_their_cached_stop_storage() {
    let doc = parse(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2">
            <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="0">
                <stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/>
            </linearGradient></defs>
            <rect id="first" width="2" height="2" fill="url(#g)"/>
            <rect id="second" x="2" width="2" height="2" fill="url(#g)"/>
        </svg>"#,
    )
    .unwrap();
    let shapes = doc.flatten();
    let Some((_, _, first)) = shapes.iter().find(|(_, _, shape)| shape.name == "first") else { panic!("first shape expected") };
    let Some(Paint::Gradient(first_gradient)) = first.fill.as_ref() else { panic!("first gradient expected") };
    let Some((_, _, second)) = shapes.iter().find(|(_, _, shape)| shape.name == "second") else { panic!("second shape expected") };
    let Some(Paint::Gradient(second_gradient)) = second.fill.as_ref() else { panic!("second gradient expected") };
    assert!(std::sync::Arc::ptr_eq(&first_gradient.stops, &second_gradient.stops));
}

/// Oversized path geometry fails with a bounded import error.
#[test]
fn oversized_svg_path_geometry_fails_with_a_bounded_import_error() {
    let data = format!("M0 0{}", "h1".repeat(pathdata::MAX_PATH_ELEMENTS + 1));
    let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg"><path d="{data}"/></svg>"#);
    let error = parse(svg.as_bytes()).unwrap_err();
    assert!(error.to_string().contains("bounded path-data work budget"), "{error}");

    let points = (0..=pathdata::MAX_PATH_ELEMENTS).map(|x| format!("{x} 0")).collect::<Vec<_>>().join(" ");
    let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg"><polyline points="{points}"/></svg>"#);
    let error = parse(svg.as_bytes()).unwrap_err();
    assert!(error.to_string().contains("bounded path-data work budget"), "{error}");
}

#[test]
fn root_svg_percentages_use_the_document_viewport() {
    for (attrs, width, height) in [
        ("width=\"100\" height=\"80\"", 100.0, 80.0),
        ("width=\"50%\" height=\"200%\"", 150.0, 300.0),
        ("", 300.0, 150.0),
        ("width=\"100\" height=\"80\" viewBox=\"0 0 200 160\"", 200.0, 160.0),
        ("width=\"NaN%\" height=\"1e400\"", 300.0, 150.0),
    ] {
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" {attrs}><rect x="25%" y="25%" width="50%" height="50%"/></svg>"#);
        let d = parse(svg.as_bytes()).unwrap();
        let shapes = d.flatten();
        assert_eq!(shapes.len(), 1);
        assert!(
            matches!(shapes[0].2.geom, Geom::Rect { x, y, w, h, .. }
            if x == width / 4.0 && y == height / 4.0 && w == width / 2.0 && h == height / 2.0),
            "{attrs}: {:?}",
            shapes[0].2.geom
        );
    }
}

#[test]
fn nested_svg_percentages_use_the_nearest_viewport() {
    let d = parse(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="80" viewBox="0 0 100 80">
            <svg x="10" y="10" width="40" height="20">
                <rect id="inner" width="50%" height="50%" fill="red"/>
                <svg x="50%" width="50%" height="50%">
                    <rect id="deep" width="50%" height="50%" fill="blue"/>
                </svg>
            </svg>
            <rect id="outer" y="60" width="50%" height="10" fill="green"/>
            <svg x="60" width="40" height="20" viewBox="0 0 200 100">
                <rect id="viewbox" width="50%" height="50%"/>
            </svg>
        </svg>"#,
    )
    .unwrap();
    let shapes = d.flatten();
    assert_eq!(shapes.len(), 4);
    for ((_, _, shape), (name, width, height)) in
        shapes.iter().zip([("inner", 20.0, 10.0), ("deep", 10.0, 5.0), ("outer", 50.0, 10.0), ("viewbox", 100.0, 50.0)])
    {
        assert_eq!(shape.name, name);
        assert!(matches!(shape.geom, Geom::Rect { w, h, .. } if w == width && h == height), "{name}: {:?}", shape.geom);
    }
    let img = rasterize(&d, 100, 80, 1.0);
    assert_eq!(px(&img, 15, 15), [1.0, 0.0, 0.0, 1.0]);
    assert_eq!(px(&img, 35, 12), [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(px(&img, 35, 17)[3], 0.0);
    assert_eq!(px(&img, 45, 65)[3], 1.0);
    assert_eq!(px(&img, 55, 65)[3], 0.0);
}

/// Non-finite opacity values never write NaN pixels.
#[test]
fn non_finite_opacity_values_do_not_write_nan_pixels() {
    let doc = parse(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="6" height="2">
            <defs><linearGradient id="g"><stop offset="0" stop-color="red" stop-opacity="NaN"/><stop offset="1" stop-color="blue"/></linearGradient></defs>
            <rect width="2" height="2" fill="red" fill-opacity="NaN"/>
            <rect x="2" width="2" height="2" fill="blue" opacity="1e400"/>
            <rect x="4" width="2" height="2" fill="url(#g)"/>
        </svg>"#,
    )
    .unwrap();
    let img = rasterize(&doc, 6, 2, 1.0);
    assert!(img.data.iter().flatten().all(|channel| channel.is_finite()));
    assert!(near(px(&img, 0, 0), [1.0, 0.0, 0.0, 1.0], 1e-3));
    assert!(near(px(&img, 3, 1), [0.0, 0.0, 1.0, 1.0], 1e-3));
    assert!(px(&img, 4, 1)[3].is_finite());
}

/// Basic shapes whose derived bounds overflow are skipped.
#[test]
fn basic_shapes_with_overflowing_derived_bounds_are_skipped() {
    let doc = parse(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2">
            <rect x="1e308" y="0" width="1e308" height="1" fill="red"/>
            <circle cx="1e308" cy="0" r="1e308" fill="blue"/>
            <circle cx="0" cy="0" r="1e300" fill="green"/>
        </svg>"#,
    )
    .unwrap();

    assert!(doc.flatten().is_empty());
    let image = rasterize(&doc, 2, 2, 1.0);
    assert!(image.data.iter().flatten().all(|channel| channel.is_finite()));
}

#[test]
fn non_finite_viewboxes_do_not_panic_or_produce_nan_geometry() {
    for attrs in ["viewBox=\"0 0 1e400 100\"", "viewBox=\"0 0 100 1e400\"", "viewBox=\"-1e400 0 100 100\""] {
        for shape in ["<rect width=\"0%\" height=\"50%\"/>", "<circle r=\"0%\"/>"] {
            let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" {attrs}>{shape}<rect width="50%" height="50%"/></svg>"#);
            let d = parse(svg.as_bytes()).unwrap();
            assert_eq!((d.width, d.height), (300.0, 150.0));
            let shapes = d.flatten();
            assert_eq!(shapes.len(), 1);
            assert!(matches!(shapes[0].2.geom, Geom::Rect { x, y, w, h, rx, ry }
                if [x, y, w, h, rx, ry].iter().all(|v| v.is_finite()) && w == 150.0 && h == 75.0));
            assert!(shapes[0].0.as_coeffs().iter().all(|v| v.is_finite()));
        }
    }
}

#[test]
fn non_finite_nested_viewports_do_not_panic_or_produce_nan_geometry() {
    for attrs in ["width=\"1e400\" height=\"10\"", "width=\"10\" height=\"1e400\""] {
        for shape in ["<rect width=\"0%\" height=\"50%\"/>", "<circle r=\"0%\"/>"] {
            let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg"><svg {attrs}>{shape}<rect width="50%" height="50%"/></svg></svg>"#);
            let d = parse(svg.as_bytes()).unwrap();
            let shapes = d.flatten();
            assert_eq!(shapes.len(), 1);
            assert!(matches!(shapes[0].2.geom, Geom::Rect { x, y, w, h, rx, ry }
                if [x, y, w, h, rx, ry].iter().all(|v| v.is_finite()) && w > 0.0 && h > 0.0));
            assert!(shapes[0].0.as_coeffs().iter().all(|v| v.is_finite()));
        }
    }
}

#[test]
fn zero_size_nested_viewport_draws_nothing() {
    for attrs in ["width=\"0\" height=\"10\"", "width=\"10\" height=\"0\""] {
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg"><svg {attrs}><rect width="50%" height="50%"/></svg></svg>"#);
        assert!(parse(svg.as_bytes()).unwrap().flatten().is_empty(), "{attrs}");
    }
}

#[test]
fn malformed_input() {
    assert!(parse(b"<html/>").is_err());
    assert!(parse(b"not xml").is_err());
    let d = parse(b"<svg xmlns='http://www.w3.org/2000/svg'><path d='M0 0 L 10'/><rect width='-5' height='5'/><text>hi</text></svg>").unwrap();
    assert_eq!(d.pixel_size(), (300, 150));
    assert_eq!(d.flatten().iter().map(|(_, _, s)| s.name.as_str()).collect::<Vec<_>>(), ["path", "text"]);
    assert!(d.skipped.is_empty());
    assert!(looks_like_svg(BASIC));
    assert!(!looks_like_svg(b"\x89PNG"));
    // The first element must be the `svg`: an HTML page with an inline SVG is not one.
    assert!(!looks_like_svg(b"<html><body><svg/></body></html>"));
}

#[test]
fn transforms() {
    let m = parse_transform("translate(10,20) rotate(90) scale(2 3)");
    let p = m * kurbo::Point::new(1.0, 1.0);
    assert!((p.x - 7.0).abs() < 1e-9 && (p.y - 22.0).abs() < 1e-9, "{p:?}");
    let m = parse_transform("matrix(1 0 0 1 5 6) skewX(45)");
    let p = m * kurbo::Point::new(0.0, 1.0);
    assert!((p.x - 6.0).abs() < 1e-9 && (p.y - 7.0).abs() < 1e-9);
}

#[test]
fn nested_entities_are_refused_instead_of_expanding_without_bound() {
    // #2129: each top-level `&b;` stays under roxmltree's per-reference cap but adds 12 500
    // nodes, so 40 KB of references expands to 5 million.
    let dtd = format!("<!ENTITY a \"{}\"><!ENTITY b \"{}\">", "<g/>".repeat(50), "&a;".repeat(250));
    let bomb = format!("<?xml version=\"1.0\"?><!DOCTYPE svg [{dtd}]><svg xmlns=\"http://www.w3.org/2000/svg\">{}</svg>", "&b;".repeat(400));
    assert!(matches!(crate::parse(bomb.as_bytes()), Err(crate::Error::Xml(_))));
    // An ordinary entity, as Illustrator declares them, still parses.
    let ok = "<?xml version=\"1.0\"?><!DOCTYPE svg [<!ENTITY w \"40\">]><svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"&w;\" height=\"5\"/></svg>";
    assert!(crate::parse(ok.as_bytes()).is_ok());
}

#[test]
fn deep_nesting_errors_instead_of_overflowing_the_stack() {
    // 100 000 nested groups overflowed the XML parser's stack and aborted the process.
    let deep = |n: usize| format!("<svg xmlns=\"http://www.w3.org/2000/svg\">{}<rect width=\"5\" height=\"5\"/>{}</svg>", "<g>".repeat(n), "</g>".repeat(n));
    assert!(matches!(crate::parse(deep(100_000).as_bytes()), Err(crate::Error::Xml(_))));
    assert!(crate::parse(deep(100).as_bytes()).is_ok());
    // Comments, CDATA, quoted '>' and self-closing tags don't count.
    let s = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><!-- {} --><![CDATA[{}]]><g title=\"a>b\">{}</g></svg>",
        "<g>".repeat(1000),
        "<g>".repeat(1000),
        "<rect/>".repeat(1000)
    );
    assert!(!craft_svg::guard::deeper_than(&s, 3) && craft_svg::guard::deeper_than(&s, 2));
    assert!(crate::parse(s.as_bytes()).is_ok());
}

/// How deep `g`'s groups nest, and how many shapes it holds.
fn depth_and_shapes(g: &Group) -> (usize, usize) {
    let mut depth = 0;
    let mut shapes = 0;
    for c in &g.children {
        match c {
            Node::Group(sub) => {
                let (d, s) = depth_and_shapes(sub);
                depth = depth.max(d + 1);
                shapes += s;
            }
            Node::Shape(_) => shapes += 1,
            Node::Image(_) => {}
        }
    }
    (depth, shapes)
}

#[test]
fn branching_use_references_stop_at_the_expansion_budget() {
    // Each group uses the one before twice: 30 levels are 2^30 copies of one rectangle, from a
    // file of a few kilobytes (#1236).
    let mut defs = String::from(r#"<g id="g0"><rect width="1" height="1"/></g>"#);
    for i in 1..=30 {
        defs += &format!(r##"<g id="g{i}"><use href="#g{p}"/><use href="#g{p}" x="1"/></g>"##, p = i - 1);
    }
    let svg = format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs>{defs}</defs><use href="#g30"/></svg>"##);
    let t0 = std::time::Instant::now();
    let e = parse(svg.as_bytes()).unwrap_err();
    assert!(e.to_string().contains("expand to more than"), "{e}");
    assert!(t0.elapsed() < std::time::Duration::from_secs(10), "{:?}", t0.elapsed());
    // Below the budget the same pattern imports whole: 2^10 rectangles.
    let small = svg.replace(r##"<use href="#g30"/></svg>"##, r##"<use href="#g10"/></svg>"##);
    let doc = parse(small.as_bytes()).unwrap();
    assert_eq!(depth_and_shapes(&doc.root).1, 1024);
}

#[test]
fn mutually_referencing_uses_are_cut_at_the_first_repeat() {
    // A uses B and B uses A, neither inside the other: once each, not down to the depth limit.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs>
        <g id="a"><rect width="1" height="1"/><use href="#b"/></g>
        <g id="b"><rect width="2" height="2"/><use href="#a"/></g>
    </defs><use href="#a"/></svg>"##;
    let doc = parse(svg.as_bytes()).unwrap();
    let (depth, shapes) = depth_and_shapes(&doc.root);
    assert_eq!(shapes, 2, "a's and b's rectangle, once each");
    assert!(depth <= 6, "{depth}");
}

#[test]
fn a_symbol_used_a_thousand_times_still_imports() {
    let uses: String = (0..1000).map(|i| format!(r##"<use href="#icon" x="{i}"/>"##)).collect();
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><symbol id="icon"><rect width="1" height="1"/><circle r="1"/><ellipse rx="1" ry="2"/></symbol></defs>{uses}</svg>"##
    );
    let doc = parse(svg.as_bytes()).unwrap();
    assert_eq!(depth_and_shapes(&doc.root).1, 3000);
}

/// An SVG with one `<style>` sheet and one rectangle per given class list.
fn styled(css: &str, rects: &[&str]) -> Vec<u8> {
    let rects: String = rects.iter().map(|attrs| format!(r#"<rect width="1" height="1" {attrs}/>"#)).collect();
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>{css}</style>{rects}</svg>"#).into_bytes()
}

#[test]
fn comma_selector_lists_share_one_declaration_block() {
    // Before #2140 every selector of a comma list got its own copy of the declaration block, so
    // `a,a,a…{…}` stored selectors × declarations strings; one selector past the cap is refused.
    let sels = vec!["rect"; MAX_CSS_SELECTORS + 1].join(",");
    let decls: String = (0..10).map(|i| format!("p{i}:v;")).collect();
    let svg = styled(&format!("{sels}{{fill:red;{decls}}}"), &[""]);
    let e = parse(&svg).unwrap_err();
    assert!(e.to_string().contains("selectors"), "{e}");
}

#[test]
fn a_style_sheet_with_too_many_declarations_errors() {
    let decls: String = (0..=MAX_CSS_DECLARATIONS).map(|i| format!("p{i}:v;")).collect();
    let svg = styled(&format!("rect{{{decls}}}"), &[""]);
    let e = parse(&svg).unwrap_err();
    assert!(e.to_string().contains("declarations"), "{e}");
}

#[test]
fn selector_lists_keep_the_css_cascade() {
    let green = Some(Paint::Color([0.0, 1.0, 0.0]));
    let blue = Some(Paint::Color([0.0, 0.0, 1.0]));
    let red = Some(Paint::Color([1.0, 0.0, 0.0]));
    let css = "rect, .b, #c { fill: #00ff00 } .b, .d { fill: #0000ff; stroke: #000000; stroke-width: 3 } rect.e, #c { fill: #ff0000 }";
    let svg = styled(css, &["", r#"class="b""#, r#"id="c" class="b""#, r#"class="b" style="fill:#00ff00""#, r##"class="e" fill="#0000ff""##, r#"class="d""#]);
    let doc = parse(&svg).unwrap();
    let shapes = doc.flatten();
    let fills: Vec<_> = shapes.iter().map(|s| s.2.fill.clone()).collect();
    // Type selector; class beats type; id beats class; inline style beats every rule; a later,
    // more specific rule beats the presentation attribute.
    assert_eq!(fills, vec![green.clone(), blue.clone(), red.clone(), green, red, blue]);
    assert!(shapes[0].2.stroke.is_none());
    // The second list's block reaches both of its selectors.
    for i in [1, 5] {
        assert_eq!(shapes[i].2.stroke.as_ref().map(|s| s.width), Some(3.0), "shape {i}");
    }
}

#[test]
fn huge_class_lists_count_against_the_matching_budget() {
    // One rule, but a 1 MB class attribute re-split on each of 100 `<use>` copies (#2140).
    let class = "a ".repeat(500_000);
    let uses: String = (0..100).map(|i| format!(r##"<use href="#r" x="{i}"/>"##)).collect();
    let svg = |uses: &str| {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>.z{{fill:red}}</style><defs><rect id="r" width="1" height="1" class="{class}"/></defs>{uses}</svg>"##
        )
    };
    let e = parse(svg(&uses).as_bytes()).unwrap_err();
    assert!(e.to_string().contains("<style> rules"), "{e}");
    let few: String = uses.split_inclusive("/>").take(10).collect();
    assert!(parse(svg(&few).as_bytes()).is_ok());
}

#[test]
fn a_selector_with_many_classes_counts_against_the_matching_budget() {
    // `.z.z.z…` lands in one class bucket, but each match checks every class it lists.
    let rule = ".z".repeat(300_000);
    let uses: String = (0..200).map(|i| format!(r##"<use href="#r" x="{i}"/>"##)).collect();
    let svg = |uses: &str| {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><style>{rule}{{fill:red}}</style><defs><rect id="r" width="1" height="1" class="z"/></defs>{uses}</svg>"##
        )
    };
    let e = parse(svg(&uses).as_bytes()).unwrap_err();
    assert!(e.to_string().contains("<style> rules"), "{e}");
    let few: String = uses.split_inclusive("/>").take(10).collect();
    assert!(parse(svg(&few).as_bytes()).is_ok());
}

#[test]
fn matching_work_past_the_budget_errors_without_doing_it() {
    // Within both sheet caps, yet one rectangle would apply 10 000 x 5 001 declarations.
    let sels = vec!["rect"; 10_000].join(",");
    let decls: String = (0..5_001).map(|i| format!("p{i}:v;")).collect();
    let svg = styled(&format!("{sels}{{{decls}}}"), &[""]);
    let e = parse(&svg).unwrap_err();
    assert!(e.to_string().contains("<style> rules"), "{e}");
    // The same sheet styles an element it does not match at no cost.
    let ok = styled(&format!("{}{{{decls}}}", vec!["circle"; 10_000].join(",")), &[""]);
    assert!(parse(&ok).is_ok());
}

#[test]
fn font_size_percentage_resolves_against_the_parent_font_size() {
    for (body, expected) in [
        (r#"<g font-size="200%"><rect width="1em" height="1em"/></g>"#, 32.0),
        (r#"<g font-size="200%"><g font-size="200%"><rect width="1em" height="1em"/></g></g>"#, 64.0),
    ] {
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">{body}</svg>"#);
        let d = parse(svg.as_bytes()).unwrap();
        let shapes = d.flatten();
        assert_eq!(shapes.len(), 1);
        assert!(matches!(shapes[0].2.geom, Geom::Rect { w, .. } if w == expected), "{body}: {:?}", shapes[0].2.geom);
    }
}

/// Build a `w` x `h` document from `nodes` for sparse-content render tests.
fn sparse_doc(w: f64, h: f64, nodes: Vec<Node>) -> Doc {
    let mut root = Group::new("root");
    root.children = nodes;
    Doc { width: w, height: h, root, skipped: Vec::new(), fonts: Default::default() }
}

/// A tiny image on a large canvas is still drawn.
#[test]
fn sparse_minified_image_on_a_large_canvas_is_still_drawn() {
    let image = Image {
        name: "i".into(),
        transform: Affine::scale(1.0 / 8.0),
        width: 8,
        height: 8,
        rgba: std::sync::Arc::new([255u8, 0, 0, 255].repeat(64)),
        opacity: 1.0,
    };
    let doc = sparse_doc(2049.0, 2049.0, vec![Node::Image(image)]);
    let img = try_rasterize(&doc, 2049, 2049, 1.0).expect("sparse image is within budget");
    assert!(px(&img, 0, 0)[3] > 0.99, "the covered pixel must not be dropped by whole-canvas budgeting");
}

/// A small shape with a many-element clip is still drawn.
#[test]
fn sparse_shape_with_a_many_element_clip_is_still_drawn() {
    let mut clip = kurbo::BezPath::new();
    clip.move_to((0.0, 0.0));
    for i in 0..1026 {
        clip.line_to((2.0 * (i % 2) as f64, 2.0 * ((i + 1) % 2) as f64));
    }
    clip.line_to((2.0, 2.0));
    clip.line_to((0.0, 2.0));
    clip.close_path();
    assert!(clip.elements().len() > 1000);
    let mut g = Group::new("clipped");
    g.clip = vec![(clip, FillRule::NonZero)];
    let doc = parse(br#"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512"><rect width="2" height="2" fill="red"/></svg>"#).unwrap();
    g.children = doc.root.children.clone();
    let doc = sparse_doc(512.0, 512.0, vec![Node::Group(g)]);
    let img = try_rasterize(&doc, 512, 512, 1.0).expect("sparse clip is within budget");
    assert!(img.data.iter().any(|p| p[3] > 0.5), "clip work is charged by clip area, not canvas area");
}

/// Sparse pattern fills on a 4K canvas all render.
#[test]
fn sparse_pattern_fills_on_a_4k_canvas_all_render() {
    let rects: String = (0..6).map(|i| format!(r#"<rect x="{}" y="0" width="2" height="2" fill="url(#p)"/>"#, i * 4)).collect();
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="3840" height="2160">
            <defs><pattern id="p" patternUnits="userSpaceOnUse" width="1" height="1"><rect width="1" height="1" fill="red"/></pattern></defs>
            {rects}</svg>"#
    );
    let doc = parse(svg.as_bytes()).unwrap();
    let img = try_rasterize(&doc, 3840, 2160, 1.0).expect("sparse patterns are within budget");
    for i in 0..6 {
        assert!(px(&img, i * 4, 0)[3] > 0.99, "rect {i} must be painted");
    }
}

/// A genuinely huge covered area is still refused.
#[test]
fn genuinely_huge_covered_area_is_still_refused() {
    // A 16392x1 strip squeezed 8:1 across the whole canvas needs 8x8 taps per pixel everywhere.
    let image = Image {
        name: "i".into(),
        transform: Affine::scale_non_uniform(1.0 / 8.0, 2049.0),
        width: 16392,
        height: 1,
        rgba: std::sync::Arc::new([255u8, 0, 0, 255].repeat(16392)),
        opacity: 1.0,
    };
    let doc = sparse_doc(2049.0, 2049.0, vec![Node::Image(image)]);
    assert_eq!(
        try_rasterize(&doc, 2049, 2049, 1.0).err(),
        Some(RasterError::WorkLimit("image sampling")),
        "a fully covered 64-tap canvas exceeds the work cap"
    );
    let img = rasterize(&doc, 2049, 2049, 1.0);
    assert!(img.data.iter().all(|p| p[3] == 0.0), "the lossy wrapper drops the refused image");
}

/// A group of `count` 1x1 red rects, each inside its own tiny clip, spread over a large canvas.
fn tiny_clipped_rects(count: usize) -> Vec<Node> {
    (0..count)
        .map(|i| {
            let (x, y) = ((i % 100) as f64 * 4.0, (i / 100) as f64 * 4.0);
            let mut g = Group::new("clipped");
            g.clip = vec![(kurbo::Rect::new(x, y, x + 2.0, y + 2.0).to_path(0.01), FillRule::NonZero)];
            let mut rect = Group::new("r");
            rect.children = parse(
                format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><rect x="{x}" y="{y}" width="1" height="1" fill="red"/></svg>"#)
                    .as_bytes(),
            )
            .map(|d| d.root.children)
            .unwrap_or_default();
            g.children = rect.children;
            Node::Group(g)
        })
        .collect()
}

/// Thousands of tiny clipped items on a big canvas cost region-proportional work: a clipped
/// group works on a crop of its clip region, so the render finishes quickly and completely.
#[test]
fn thousands_of_tiny_clips_on_a_large_canvas_finish_quickly() {
    let doc = sparse_doc(2048.0, 2048.0, tiny_clipped_rects(3000));
    let start = std::time::Instant::now();
    let img = try_rasterize(&doc, 2048, 2048, 1.0).expect("tiny clips stay within every budget");
    assert!(start.elapsed() < std::time::Duration::from_secs(20), "region-bounded work: {:?}", start.elapsed());
    assert!(px(&img, 0, 0)[3] > 0.99 && px(&img, 396, 28 * 4)[3] > 0.99);
}

/// Thousands of tiny pattern-filled shapes and tiny images on a big canvas finish quickly because
/// masks and scans cover only each item's region.
#[test]
fn thousands_of_tiny_pattern_and_image_items_on_a_large_canvas_finish_quickly() {
    let mut nodes = Vec::new();
    let rects: String = (0..3000).map(|i| format!(r#"<rect x="{}" y="{}" width="2" height="2" fill="url(#p)"/>"#, (i % 100) * 4, (i / 100) * 4)).collect();
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="3840" height="2160">
            <defs><pattern id="p" patternUnits="userSpaceOnUse" width="1" height="1"><rect width="1" height="1" fill="red"/></pattern></defs>
            {rects}</svg>"#
    );
    nodes.extend(parse(svg.as_bytes()).unwrap().root.children);
    for i in 0..3000 {
        nodes.push(Node::Image(Image {
            name: "i".into(),
            transform: Affine::translate(((i % 100) as f64 * 4.0, 100.0 + (i / 100) as f64 * 4.0)),
            width: 1,
            height: 1,
            rgba: std::sync::Arc::new(vec![0, 255, 0, 255]),
            opacity: 1.0,
        }));
    }
    let doc = sparse_doc(3840.0, 2160.0, nodes);
    let start = std::time::Instant::now();
    let img = try_rasterize(&doc, 3840, 2160, 1.0).expect("tiny items stay within every budget");
    assert!(start.elapsed() < std::time::Duration::from_secs(20), "region-bounded work: {:?}", start.elapsed());
    assert!(px(&img, 396, 0)[3] > 0.99 && px(&img, 396, 100)[3] > 0.99);
}

#[test]
fn gradient_stops_shared_across_references_are_not_charged_per_copy() {
    // 4,000 stops referenced by 2,100 shapes would be 8.4 million stops if copied, but resolved
    // gradients share one stop array, so the import keeps only the 4,000 and succeeds.
    let stops: String = (0..4000).map(|i| format!("<stop offset=\"{}\" stop-color=\"red\"/>", i as f64 / 4000.0)).collect();
    let rects = "<rect width=\"1\" height=\"1\" fill=\"url(#g)\"/>".repeat(2100);
    let svg = format!("<svg xmlns=\"http://www.w3.org/2000/svg\"><defs><linearGradient id=\"g\">{stops}</linearGradient></defs>{rects}</svg>");
    assert!(parse(svg.as_bytes()).is_ok());
}

#[test]
fn nested_knockout_groups_stop_at_the_draw_budget() {
    // Each knockout level draws its children twice and each non-isolated level twice more:
    // 30 nested levels would be 4^30 draws. The draw budget ends it. The wait is long because the
    // budget is a count of draws, not time: the render took 1 s on a quiet CI machine and over 20 s
    // on a loaded one, and 4^30 draws would never finish at all.
    let mut g = Group::new("leaf");
    g.children.push(Node::Shape(Shape {
        name: "s".into(),
        geom: Geom::Rect { x: 0.0, y: 0.0, w: 4.0, h: 4.0, rx: 0.0, ry: 0.0 },
        transform: Affine::IDENTITY,
        fill: Some(Paint::Color([1.0, 0.0, 0.0])),
        fill_opacity: 1.0,
        fill_rule: FillRule::NonZero,
        stroke: None,
        opacity: 1.0,
    }));
    for _ in 0..30 {
        let mut p = Group::new("k");
        p.knockout = true;
        p.isolated = false;
        p.children.push(Node::Group(g));
        g = p;
    }
    let doc = Doc { width: 4.0, height: 4.0, root: g, skipped: vec![], fonts: Default::default() };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(rasterize(&doc, 4, 4, 1.0).width).ok());
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(120)).expect("rendering finishes"), 4);
}

fn solid_rect(r: kurbo::Rect, c: [f64; 3]) -> Node {
    Node::Shape(Shape {
        name: "rect".into(),
        geom: Geom::Rect { x: r.x0, y: r.y0, w: r.width(), h: r.height(), rx: 0.0, ry: 0.0 },
        transform: Affine::IDENTITY,
        fill: Some(Paint::Color(c)),
        fill_opacity: 1.0,
        fill_rule: FillRule::NonZero,
        stroke: None,
        opacity: 1.0,
    })
}

/// A PDF-style clipping group (not isolated: blend modes inside reach the backdrop).
fn clip_group(r: kurbo::Rect, children: Vec<Node>) -> Node {
    let mut g = Group::new("Clip Group");
    g.clip.push((kurbo::Shape::to_path(&r, 0.1), FillRule::NonZero));
    g.isolated = false;
    g.children = children;
    Node::Group(g)
}

fn doc_of(w: f64, h: f64, children: Vec<Node>) -> Doc {
    let mut root = Group::new("page");
    root.children = children;
    Doc { width: w, height: h, root, skipped: vec![], fonts: Default::default() }
}

/// Nested clipping groups over a backdrop: the content shows where every clip covers, half
/// where a clip edge halves a pixel, and the backdrop everywhere else (#2895: plain clipping
/// groups are drawn on surfaces the size of their clip).
#[test]
fn nested_clip_groups_keep_the_backdrop_outside_their_clips() {
    let blue = [0.0, 0.0, 1.0];
    let red = [1.0, 0.0, 0.0];
    let inner = clip_group(kurbo::Rect::new(10.5, 0.0, 20.0, 40.0), vec![solid_rect(kurbo::Rect::new(0.0, 0.0, 40.0, 40.0), red)]);
    let doc =
        doc_of(40.0, 40.0, vec![solid_rect(kurbo::Rect::new(0.0, 0.0, 40.0, 40.0), blue), clip_group(kurbo::Rect::new(5.0, 5.0, 35.0, 35.0), vec![inner])]);
    let img = rasterize(&doc, 40, 40, 1.0);
    let (r, b) = ([1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]);
    for (x, y, want) in [(15, 20, r), (11, 6, r), (19, 34, r), (25, 20, b), (15, 2, b), (15, 36, b), (9, 20, b), (21, 20, b)] {
        assert!(near(px(&img, x, y), want, 1e-3), "({x}, {y}): {:?}", px(&img, x, y));
    }
    assert!(near(px(&img, 10, 20), [0.5, 0.0, 0.5, 1.0], 0.02), "half-covered edge pixel {:?}", px(&img, 10, 20));
    // Scaled 4×: the clip edge at 10.5 lands on a pixel boundary (42), hard on both sides.
    let big = rasterize(&doc, 160, 160, 4.0);
    assert!(near(px(&big, 41, 80), b, 0.01) && near(px(&big, 42, 80), r, 0.01), "{:?} {:?}", px(&big, 41, 80), px(&big, 42, 80));
}

/// A clipping group whose content blends (Multiply) still composites with the real backdrop:
/// red multiplied over blue is black inside the clip, blue outside.
#[test]
fn a_blend_mode_inside_a_clip_group_reaches_the_backdrop() {
    let mut multiply = Group::new("Multiply");
    multiply.blend = BlendMode::Multiply;
    multiply.children = vec![solid_rect(kurbo::Rect::new(0.0, 0.0, 20.0, 20.0), [1.0, 0.0, 0.0])];
    let doc = doc_of(
        20.0,
        20.0,
        vec![
            solid_rect(kurbo::Rect::new(0.0, 0.0, 20.0, 20.0), [0.0, 0.0, 1.0]),
            clip_group(kurbo::Rect::new(5.0, 5.0, 15.0, 15.0), vec![Node::Group(multiply)]),
        ],
    );
    let img = rasterize(&doc, 20, 20, 1.0);
    assert!(near(px(&img, 10, 10), [0.0, 0.0, 0.0, 1.0], 1e-3), "{:?}", px(&img, 10, 10));
    assert!(near(px(&img, 2, 10), [0.0, 0.0, 1.0, 1.0], 1e-3), "{:?}", px(&img, 2, 10));
}

/// A pattern tile is a tree of its own: a clip group inside it that blends (Multiply) against the
/// tile's backdrop must not be drawn as a plain clip just because the pattern fill sits inside an
/// outer plain clipping group. Red multiplied over the tile's blue is black inside the inner clip.
#[test]
fn a_pattern_inside_a_plain_clip_group_keeps_its_own_backdrop_analysis() {
    let mut multiply = Group::new("Multiply");
    multiply.blend = BlendMode::Multiply;
    multiply.children = vec![solid_rect(kurbo::Rect::new(0.0, 0.0, 20.0, 20.0), [1.0, 0.0, 0.0])];
    let mut content = Group::new("tile");
    content.children = vec![
        solid_rect(kurbo::Rect::new(0.0, 0.0, 20.0, 20.0), [0.0, 0.0, 1.0]),
        clip_group(kurbo::Rect::new(8.0, 8.0, 12.0, 12.0), vec![Node::Group(multiply)]),
    ];
    let pattern = Pattern {
        x: 0.0,
        y: 0.0,
        width: 20.0,
        height: 20.0,
        pattern_units: PatternUnits::UserSpaceOnUse,
        content_units: PatternUnits::UserSpaceOnUse,
        transform: Affine::IDENTITY,
        content: std::sync::Arc::new(content),
        render_complexity: 4,
        fallback: None,
    };
    let Node::Shape(mut filled) = solid_rect(kurbo::Rect::new(0.0, 0.0, 20.0, 20.0), [0.0; 3]) else { panic!("solid_rect returns a shape") };
    filled.fill = Some(Paint::Pattern(pattern));
    let doc = doc_of(20.0, 20.0, vec![clip_group(kurbo::Rect::new(2.0, 2.0, 18.0, 18.0), vec![Node::Shape(filled)])]);
    let img = rasterize(&doc, 20, 20, 1.0);
    assert!(near(px(&img, 10, 10), [0.0, 0.0, 0.0, 1.0], 1e-3), "inner clip {:?}", px(&img, 10, 10));
    assert!(near(px(&img, 4, 10), [0.0, 0.0, 1.0, 1.0], 1e-3), "tile backdrop {:?}", px(&img, 4, 10));
    assert!(px(&img, 0, 10)[3] < 1e-3, "outside the outer clip {:?}", px(&img, 0, 10));
}

/// A stroke reaches past its path's bounds by half its width: a horizontal line (a path
/// without height) stroked 4 px wide covers 4 rows, and its butt caps end at the path's ends.
#[test]
fn a_stroke_draws_its_full_width_past_the_path_bounds() {
    let mut line = BezPath::new();
    line.move_to((5.0, 20.0));
    line.line_to((35.0, 20.0));
    let shape = Node::Shape(Shape {
        name: "line".into(),
        geom: Geom::Path(line),
        transform: Affine::IDENTITY,
        fill: None,
        fill_opacity: 1.0,
        fill_rule: FillRule::NonZero,
        stroke: Some(Stroke { paint: Paint::Color([0.0, 0.0, 0.0]), opacity: 1.0, width: 4.0, cap: Cap::Butt, join: Join::Miter, miter: 4.0, dash: None }),
        opacity: 1.0,
    });
    let img = rasterize(&doc_of(40.0, 40.0, vec![shape]), 40, 40, 1.0);
    for y in 18..22 {
        assert!(px(&img, 20, y)[3] > 0.99, "row {y}: {:?}", px(&img, 20, y));
    }
    for (x, y) in [(20, 17), (20, 22), (3, 20), (36, 20)] {
        assert!(px(&img, x, y)[3] < 0.01, "({x}, {y}): {:?}", px(&img, x, y));
    }
}

/// Bytes of `n` RGBA f32 surfaces of `w`×`h` pixels (a surface budget for the tests below).
fn surfaces(n: f64, w: u32, h: u32) -> usize {
    (n * f64::from(w) * f64::from(h) * 16.0) as usize
}

/// #2895: an A4 page continuously rasterised at 400 % is a 128 MB surface, and every nested
/// clipping group used to copy the backdrop and draw on a second surface of that size, so the
/// second level of clips ran past the 512 MB surface budget and its artwork was dropped. Clip
/// groups now draw on surfaces the size of their clip: with room for four canvas-size surfaces,
/// artwork inside four nested clips still draws (it used to need nine).
#[test]
fn deeply_clipped_artwork_draws_within_the_surface_budget() {
    let red = [1.0, 0.0, 0.0];
    let mut node = solid_rect(kurbo::Rect::new(0.0, 0.0, 300.0, 300.0), red);
    for i in 1..=4 {
        let inset = 10.0 * f64::from(i);
        node = clip_group(kurbo::Rect::new(inset, inset, 300.0 - inset, 300.0 - inset), vec![node]);
    }
    let img = crate::raster::rasterize_with_budget(&doc_of(300.0, 300.0, vec![node]), 300, 300, Affine::IDENTITY, surfaces(4.0, 300, 300));
    assert_eq!((img.width, img.height), (300, 300));
    assert!(near(px(&img, 150, 150), [1.0, 0.0, 0.0, 1.0], 1e-3), "centre {:?}", px(&img, 150, 150));
    assert!(near(px(&img, 45, 150), [1.0, 0.0, 0.0, 1.0], 1e-3), "just inside every clip {:?}", px(&img, 45, 150));
    assert!(px(&img, 35, 150)[3] < 0.01, "outside the outermost clip {:?}", px(&img, 35, 150));
}

/// #2895: clips that cover the whole canvas around the artwork inside them (a page clip, an
/// artboard clip, the outermost groups of most PDF pages) change no pixel, so they are drawn
/// without a surface: with room for two and a half canvas-size surfaces, the artwork inside two
/// of them still draws, and an inner clip still cuts it.
#[test]
fn canvas_covering_clips_draw_without_a_surface() {
    let red = [1.0, 0.0, 0.0];
    let art = clip_group(kurbo::Rect::new(150.0, 0.0, 300.0, 350.0), vec![solid_rect(kurbo::Rect::new(100.0, 100.0, 250.0, 250.0), red)]);
    let page = clip_group(kurbo::Rect::new(0.0, 0.0, 350.0, 350.0), vec![art]);
    let outer = clip_group(kurbo::Rect::new(-1.0, -1.0, 351.0, 351.0), vec![page]);
    let img = crate::raster::rasterize_with_budget(&doc_of(350.0, 350.0, vec![outer]), 350, 350, Affine::IDENTITY, surfaces(2.5, 350, 350));
    assert_eq!((img.width, img.height), (350, 350));
    for (x, y) in [(200, 200), (151, 101), (248, 248)] {
        assert!(near(px(&img, x, y), [1.0, 0.0, 0.0, 1.0], 1e-3), "({x}, {y}): {:?}", px(&img, x, y));
    }
    for (x, y) in [(120, 200), (148, 200), (200, 90), (260, 200)] {
        assert!(px(&img, x, y)[3] < 0.01, "({x}, {y}): {:?}", px(&img, x, y));
    }
}

/// Take a tree apart without recursing (a deep one would overflow the stack when dropped).
fn dismantle(mut nodes: Vec<Node>) {
    while let Some(n) = nodes.pop() {
        if let Node::Group(mut g) = n {
            nodes.append(&mut g.children);
        }
    }
}

/// Never crash: drawing recurses, and clipping groups nested twenty thousand deep (a crafted
/// file) are drawn without running out of stack, on a thread with a small one; groups past the
/// nesting limit are not drawn, shallower artwork is.
#[test]
fn clip_groups_nested_without_end_do_not_overflow_the_stack() {
    let run = std::thread::Builder::new().stack_size(4 << 20).spawn(|| {
        let mut node = solid_rect(kurbo::Rect::new(0.0, 0.0, 64.0, 64.0), [1.0, 0.0, 0.0]);
        for _ in 0..20_000 {
            node = clip_group(kurbo::Rect::new(0.0, 0.0, 64.0, 64.0), vec![node]);
        }
        let shallow = solid_rect(kurbo::Rect::new(0.0, 0.0, 8.0, 8.0), [0.0, 0.0, 1.0]);
        let doc = doc_of(64.0, 64.0, vec![node, shallow]);
        let img = rasterize(&doc, 64, 64, 1.0);
        let out = (img.width, img.height, px(&img, 4, 4), px(&img, 40, 40));
        dismantle(vec![Node::Group(doc.root)]);
        out
    });
    let (w, h, shallow, deep) = run.unwrap().join().unwrap();
    assert_eq!((w, h), (64, 64));
    assert!(near(shallow, [0.0, 0.0, 1.0, 1.0], 1e-3), "{shallow:?}");
    assert!(deep[3] < 0.01, "artwork past the nesting limit is not drawn: {deep:?}");
}

/// Only a rectangle along the pixel grid's axes counts as a clip that can be skipped: a
/// rotated square or a path that folds back on itself does not.
#[test]
fn axis_rect_recognises_only_axis_aligned_rectangles() {
    use crate::raster::axis_rect;
    let rect = kurbo::Shape::to_path(&kurbo::Rect::new(1.0, 2.0, 5.0, 7.0), 0.1);
    assert_eq!(axis_rect(&rect, Affine::IDENTITY), Some(kurbo::Rect::new(1.0, 2.0, 5.0, 7.0)));
    assert_eq!(axis_rect(&rect, Affine::scale(2.0)), Some(kurbo::Rect::new(2.0, 4.0, 10.0, 14.0)));
    assert_eq!(axis_rect(&rect, Affine::rotate(0.3)), None);
    let mut folded = BezPath::new();
    folded.move_to((0.0, 0.0));
    folded.line_to((10.0, 0.0));
    folded.line_to((10.0, 10.0));
    folded.line_to((10.0, 0.0));
    folded.close_path();
    assert_eq!(axis_rect(&folded, Affine::IDENTITY), None);
}

#[test]
fn css_cascade_specificity_display_visibility_and_group_opacity_parity() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="20">
        <style>
            rect { fill: #ff0000; }
            .cls { fill: #00ff00; }
            .cls.hi { fill: #00ffff; }
            #exact { fill: #0000ff; }
            .gone { display: none; }
        </style>
        <rect id="elem" x="0" y="0" width="10" height="10" fill="#808080"/>
        <rect id="cls" class="cls" x="10" y="0" width="10" height="10" fill="#808080"/>
        <rect id="multi" class="cls hi" x="20" y="0" width="10" height="10"/>
        <rect id="exact" class="cls hi" x="30" y="0" width="10" height="10"/>
        <rect id="inline" class="cls hi" x="40" y="0" width="10" height="10" style="fill: #ffff00"/>
        <g class="gone"><rect x="50" y="0" width="10" height="10" fill="#ff00ff"/></g>
        <g visibility="hidden">
            <rect x="0" y="10" width="10" height="10" fill="#ff0000"/>
            <rect x="10" y="10" width="10" height="10" style="fill: #00ff00" visibility="visible"/>
        </g>
        <g opacity="0.5">
            <rect x="20" y="10" width="10" height="10" style="fill: #ff0000"/>
            <rect x="20" y="10" width="10" height="10" style="fill: #0000ff"/>
        </g>
    </svg>"##;
    let doc = parse(svg).unwrap();
    let shapes = doc.flatten();
    // 5 top-row rects + 1 visible child in hidden group + 2 rects in opacity group = 8.
    assert_eq!(shapes.len(), 8);
    assert_eq!(shapes[0].2.fill, Some(Paint::Color([1.0, 0.0, 0.0])));
    assert_eq!(shapes[1].2.fill, Some(Paint::Color([0.0, 1.0, 0.0])));
    assert_eq!(shapes[2].2.fill, Some(Paint::Color([0.0, 1.0, 1.0])));
    assert_eq!(shapes[3].2.fill, Some(Paint::Color([0.0, 0.0, 1.0])));
    assert_eq!(shapes[4].2.fill, Some(Paint::Color([1.0, 1.0, 0.0])));
    // Group opacity multiplies in flatten() rather than mutating child fill_opacity.
    assert!((shapes[6].1 - 0.5).abs() < 1e-12);
    assert!((shapes[6].2.fill_opacity - 1.0).abs() < 1e-12);

    let img = rasterize(&doc, 60, 20, 1.0);
    assert!(near(px(&img, 5, 5), [1.0, 0.0, 0.0, 1.0], 1e-3));
    assert!(near(px(&img, 15, 5), [0.0, 1.0, 0.0, 1.0], 1e-3));
    assert!(near(px(&img, 25, 5), [0.0, 1.0, 1.0, 1.0], 1e-3));
    assert!(near(px(&img, 35, 5), [0.0, 0.0, 1.0, 1.0], 1e-3));
    assert!(near(px(&img, 45, 5), [1.0, 1.0, 0.0, 1.0], 1e-3));
    // display:none suppresses the entire subtree.
    assert_eq!(px(&img, 55, 5)[3], 0.0);
    // visibility:hidden suppresses the first child, visibility:visible restores the second.
    assert_eq!(px(&img, 5, 15)[3], 0.0);
    assert!(near(px(&img, 15, 15), [0.0, 1.0, 0.0, 1.0], 1e-3));
    // Isolated group opacity: blue over red inside opacity=0.5 yields premultiplied [0, 0, 0.5, 0.5],
    // without red bleeding through the opaque blue rect.
    assert!(near(px(&img, 25, 15), [0.0, 0.0, 0.5, 0.5], 2e-3));
}

#[test]
fn inherited_attributes_current_color_and_use_inheritance_parity() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="50" height="20">
        <defs>
            <rect id="tpl" width="8" height="8"/>
            <rect id="own" width="8" height="8" fill="#00ff00"/>
        </defs>
        <g color="#ff0000" fill="currentColor" fill-opacity="0.5" stroke="#0000ff" stroke-width="2"
           stroke-linecap="round" stroke-linejoin="bevel" stroke-miterlimit="6"
           stroke-dasharray="4 2" stroke-dashoffset="1" fill-rule="evenodd">
            <rect id="inherited" x="2" y="2" width="6" height="6"/>
            <rect id="override" x="12" y="2" width="6" height="6" color="#00ff00" fill-opacity="1" stroke="none"/>
            <use id="u-tpl" href="#tpl" x="21" y="1" fill="#ffff00" stroke="none"/>
            <use id="u-own" href="#own" x="31" y="1" fill="#ffff00" stroke="none"/>
        </g>
    </svg>"##;
    let doc = parse(svg).unwrap();
    let shapes = doc.flatten();
    assert_eq!(shapes.len(), 4);

    let inh = shapes[0].2;
    assert_eq!(inh.fill, Some(Paint::Color([1.0, 0.0, 0.0])));
    assert!((inh.fill_opacity - 0.5).abs() < 1e-12);
    assert_eq!(inh.fill_rule, FillRule::EvenOdd);
    let st = inh.stroke.as_ref().expect("inherited stroke");
    assert_eq!(st.paint, Paint::Color([0.0, 0.0, 1.0]));
    assert_eq!(st.width, 2.0);
    assert_eq!(st.cap, Cap::Round);
    assert_eq!(st.join, Join::Bevel);
    assert_eq!(st.miter, 6.0);
    assert_eq!(st.dash, Some((vec![4.0, 2.0], 1.0)));

    let ovr = shapes[1].2;
    assert_eq!(ovr.fill, Some(Paint::Color([0.0, 1.0, 0.0])));
    assert!((ovr.fill_opacity - 1.0).abs() < 1e-12);
    assert!(ovr.stroke.is_none());

    // <use> passes its inherited fill to #tpl (which has no fill), while #own keeps its own fill.
    assert_eq!(shapes[2].2.fill, Some(Paint::Color([1.0, 1.0, 0.0])));
    assert_eq!(shapes[3].2.fill, Some(Paint::Color([0.0, 1.0, 0.0])));

    let img = rasterize(&doc, 50, 20, 1.0);
    assert!(near(px(&img, 15, 5), [0.0, 1.0, 0.0, 1.0], 1e-3));
    // Both <use> elements inherit fill-opacity="0.5" from the enclosing <g>.
    assert!(near(px(&img, 25, 5), [0.5, 0.5, 0.0, 0.5], 1e-3));
    assert!(near(px(&img, 35, 5), [0.0, 0.5, 0.0, 0.5], 1e-3));
}

#[test]
fn length_units_and_font_size_inheritance_parity() {
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" viewBox="0 0 200 100">
        <g font-size="20">
            <rect id="em" x="1em" y="2ex" width="2em" height="2ex" stroke="black" stroke-width="0.25em"/>
            <rect id="abs" x="1in" y="1pc" width="72pt" height="2.54cm"/>
            <rect id="mm" x="25.4mm" y="0" width="10%" height="20%"/>
        </g>
    </svg>"#;
    let doc = parse(svg).unwrap();
    let shapes = doc.flatten();
    assert_eq!(shapes.len(), 3);

    let (em, abs, mm) = (shapes[0].2, shapes[1].2, shapes[2].2);
    assert!(matches!(em.geom, Geom::Rect { x, y, w, h, .. }
        if (x - 20.0).abs() < 1e-9 && (y - 20.0).abs() < 1e-9 && (w - 40.0).abs() < 1e-9 && (h - 20.0).abs() < 1e-9));
    assert!((em.stroke.as_ref().unwrap().width - 5.0).abs() < 1e-9);
    assert!(matches!(abs.geom, Geom::Rect { x, y, w, h, .. }
        if (x - 96.0).abs() < 1e-9 && (y - 16.0).abs() < 1e-9 && (w - 96.0).abs() < 1e-9 && (h - 96.0).abs() < 1e-9));
    assert!(matches!(mm.geom, Geom::Rect { x, w, h, .. }
        if (x - 96.0).abs() < 1e-9 && (w - 20.0).abs() < 1e-9 && (h - 20.0).abs() < 1e-9));
}

#[test]
fn viewbox_preserve_aspect_ratio_and_implicit_dimensions_parity() {
    // Non-zero min-x/min-y and preserveAspectRatio modes into an 80x40 viewport.
    for (par, pt_expect) in [
        ("none", (40.0, 20.0)),
        ("xMidYMid meet", (40.0, 20.0)),
        ("xMinYMin meet", (20.0, 20.0)),
        ("xMaxYMax meet", (60.0, 20.0)),
        ("xMidYMid slice", (40.0, 20.0)),
        ("xMinYMin slice", (40.0, 40.0)),
    ] {
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40" viewBox="10 20 20 20" preserveAspectRatio="{par}">
                <rect x="10" y="20" width="20" height="20" fill="red"/>
            </svg>"#
        );
        let doc = parse(svg.as_bytes()).unwrap();
        let shapes = doc.flatten();
        assert_eq!(shapes.len(), 1);
        // Center of viewBox (20, 30) in root pixel space.
        let center = shapes[0].0 * kurbo::Point::new(20.0, 30.0);
        assert!((center.x - pt_expect.0).abs() < 1e-9 && (center.y - pt_expect.1).abs() < 1e-9, "{par}: {center:?}");
    }

    // Omitted width/height derive from viewBox aspect ratio.
    let implicit = parse(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50"/>"#).unwrap();
    assert_eq!((implicit.width, implicit.height), (100.0, 50.0));
    let only_w = parse(br#"<svg xmlns="http://www.w3.org/2000/svg" width="200" viewBox="0 0 100 50"/>"#).unwrap();
    assert_eq!((only_w.width, only_w.height), (200.0, 100.0));
    let only_h = parse(br#"<svg xmlns="http://www.w3.org/2000/svg" height="25" viewBox="0 0 100 50"/>"#).unwrap();
    assert_eq!((only_h.width, only_h.height), (50.0, 25.0));
}

#[test]
fn transform_functions_chaining_and_raster_parity() {
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40">
        <g transform="translate(20, 20) rotate(90)">
            <rect id="rot" x="-5" y="-5" width="10" height="10" fill="red"/>
        </g>
        <rect id="pivot" x="0" y="0" width="10" height="10" transform="rotate(180 5 5)" fill="blue"/>
        <rect id="skew" x="0" y="0" width="4" height="4" transform="translate(2, 24) skewX(45)" fill="green"/>
        <rect id="mat" x="0" y="0" width="4" height="4" transform="matrix(2 0 0 2 24 24)" fill="yellow"/>
    </svg>"#;
    let doc = parse(svg).unwrap();
    let shapes = doc.flatten();
    assert_eq!(shapes.len(), 4);

    // rotate(180 5 5) maps (0, 0) -> (10, 10) and keeps the [0,10]^2 square covered.
    let p = shapes[1].0 * kurbo::Point::new(0.0, 0.0);
    assert!((p.x - 10.0).abs() < 1e-9 && (p.y - 10.0).abs() < 1e-9);
    // skewX(45) at y=2 shifts x by +2 -> (0, 2) lands at (2+2, 26) = (4, 26).
    let s = shapes[2].0 * kurbo::Point::new(0.0, 2.0);
    assert!((s.x - 4.0).abs() < 1e-9 && (s.y - 26.0).abs() < 1e-9);

    let img = rasterize(&doc, 40, 40, 1.0);
    assert!(near(px(&img, 20, 20), [1.0, 0.0, 0.0, 1.0], 1e-3));
    assert!(near(px(&img, 5, 5), [0.0, 0.0, 1.0, 1.0], 1e-3));
    assert!(near(px(&img, 6, 26), [0.0, 128.0 / 255.0, 0.0, 1.0], 1e-3));
    assert!(near(px(&img, 28, 28), [1.0, 1.0, 0.0, 1.0], 1e-3));
}

#[test]
fn paint_references_gradients_fallbacks_and_stroke_styles_parity() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="80" height="40">
        <defs>
            <linearGradient id="base-stops">
                <stop offset="0%" stop-color="#ff0000"/>
                <stop offset="100%" stop-color="#0000ff"/>
            </linearGradient>
            <linearGradient id="inherited-grad" xlink:href="#base-stops" x1="0" y1="0" x2="10" y2="0" gradientUnits="userSpaceOnUse" spreadMethod="reflect"/>
            <radialGradient id="rad" cx="50.5" cy="10.5" r="10" fx="50.5" fy="10.5" gradientUnits="userSpaceOnUse">
                <stop offset="0" stop-color="#ffffff"/>
                <stop offset="1" stop-color="#00ff00"/>
            </radialGradient>
        </defs>
        <rect id="grad" x="0" y="0" width="20" height="10" fill="url(#inherited-grad)"/>
        <rect id="rad-rect" x="40" y="0" width="20" height="20" fill="url(#rad)"/>
        <rect id="fallback" x="0" y="20" width="10" height="10" fill="url(#missing) #ff00ff" stroke="url(#missing) #00ffff" stroke-width="2"/>
        <path id="evenodd" d="M20 20 H36 V36 H20 Z M24 24 V32 H32 V24 Z" fill="#00ff00" fill-rule="evenodd"/>
        <path id="dashed" d="M40 30 H76" fill="none" stroke="#ffffff" stroke-width="4" stroke-linecap="square" stroke-dasharray="6 8" stroke-dashoffset="0"/>
    </svg>"##;
    let doc = parse(svg).unwrap();
    let shapes = doc.flatten();
    assert_eq!(shapes.len(), 5);

    let Some(Paint::Gradient(lg)) = &shapes[0].2.fill else { panic!("linearGradient expected") };
    assert!(!lg.bbox_units);
    assert_eq!(lg.spread, Spread::Reflect);
    assert_eq!(lg.stops.len(), 2);

    assert_eq!(shapes[2].2.fill, Some(Paint::Color([1.0, 0.0, 1.0])));
    assert_eq!(shapes[2].2.stroke.as_ref().map(|s| &s.paint), Some(&Paint::Color([0.0, 1.0, 1.0])));

    let img = rasterize(&doc, 80, 40, 1.0);
    // Reflected gradient: red at x=0, blue at x=10, back toward red at x=19.
    assert!(px(&img, 0, 5)[0] > 0.8 && px(&img, 10, 5)[2] > 0.8 && px(&img, 19, 5)[0] > 0.8);
    // Fallback solid fill.
    assert!(near(px(&img, 5, 25), [1.0, 0.0, 1.0, 1.0], 1e-3));
    // Dashed stroke (6 on, 8 off, square cap extends each end by 2): on at x=43, gap at x=50.
    assert!(near(px(&img, 43, 30), [1.0, 1.0, 1.0, 1.0], 1e-3));
    assert_eq!(px(&img, 50, 30)[3], 0.0);
}

/// Parse `body` in a 400×200 document.
fn text_doc(body: &str) -> Doc {
    parse(format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200">{body}</svg>"#).as_bytes()).unwrap()
}

/// The ink bounds of each shape in the document, in paint order.
fn inks(d: &Doc) -> Vec<kurbo::Rect> {
    d.flatten().iter().map(|(m, _, s)| (*m * s.geom.to_path()).bounding_box()).collect()
}

fn ink(body: &str) -> kurbo::Rect {
    inks(&text_doc(body)).into_iter().reduce(|a, b| a.union(b)).unwrap()
}

fn close(a: kurbo::Rect, b: kurbo::Rect) -> bool {
    [a.x0 - b.x0, a.y0 - b.y0, a.x1 - b.x1, a.y1 - b.y1].iter().all(|d| d.abs() < 0.01)
}

#[test]
fn text_stands_on_its_position_at_its_font_size() {
    let r = ink(r#"<text x="50" y="120" font-size="40">H</text>"#);
    assert!((r.y1 - 120.0).abs() < 0.5, "the baseline is at y: {r:?}");
    assert!(r.x0 >= 50.0 && r.x0 < 60.0, "it starts at x: {r:?}");
    assert!(r.height() > 20.0 && r.height() < 40.0, "a capital is shorter than the em: {r:?}");
    let twice = ink(r#"<text x="25" y="60" font-size="20" transform="scale(2)">H</text>"#);
    assert!(close(r, twice), "{r:?} {twice:?}");
}

#[test]
fn a_font_reads_the_same_from_attributes_css_and_ancestors() {
    let want = ink(r#"<text y="50" font-family="monospace" font-size="16pt" font-weight="bold" font-style="italic">ab</text>"#);
    for body in [
        r#"<text y="50" style="font: italic 700 16pt/1.5 'JetBrains Mono', Arial">ab</text>"#,
        r#"<style>.t { font-family: monospace; font-size: 200%; font-weight: bolder; font-style: italic }</style>
           <g font-size="8pt"><text y="50" class="t" font-family="serif">ab</text></g>"#,
        r##"<defs><text id="t" y="50">ab</text></defs>
           <use href="#t" font-family="monospace" font-size="16pt" font-weight="bold" font-style="italic"/>"##,
    ] {
        assert!(close(ink(body), want), "{body}");
    }
    assert!(!close(ink(r#"<text y="50" font-size="16pt">ab</text>"#), want));
    let root = br#"<svg xmlns="http://www.w3.org/2000/svg" font-size="20"><g font-size="7"><text y="50" font-size="2rem">ab</text></g></svg>"#;
    assert!(close(inks(&parse(root).unwrap())[0], ink(r#"<text y="50" font-size="40">ab</text>"#)), "`rem` is the root's size");
}

#[test]
fn letters_kern_and_join_across_elements_in_the_same_font() {
    for (whole, parts) in [("AVA", "A<tspan>V</tspan><tspan>A</tspan>"), ("ffi", "f<tspan>f</tspan><tspan>i</tspan>")] {
        let set = |text: &str| ink(&format!(r#"<text y="50" font-family="serif">{text}</text>"#));
        assert!(close(set(whole), set(parts)), "{whole}: {:?} {:?}", set(whole), set(parts));
    }
    let joined = text_doc(r#"<text y="50" font-family="serif">f<tspan>f</tspan><tspan>i</tspan></text>"#);
    assert_eq!(joined.flatten().len(), 1, "one glyph stands for the three letters");
}

#[test]
fn letters_that_look_different_do_not_share_a_ligature() {
    // (the serif font joins `ffi`)
    let d = text_doc(r##"<text y="50" font-family="serif">f<tspan fill="#ff0000">fi</tspan></text>"##);
    let fills: Vec<_> = d.flatten().iter().map(|(_, _, s)| s.fill.clone()).collect();
    assert_eq!(fills, [Some(Paint::Color([0.0; 3])), Some(Paint::Color([1.0, 0.0, 0.0]))]);
    let shown = text_doc(r#"<text y="50" font-family="serif" visibility="hidden">f<tspan visibility="visible">fi</tspan></text>"#);
    assert_eq!(inks(&shown).len(), 1, "the hidden letter doesn't take the others along");
}

#[test]
fn stroke_lengths_in_em_follow_the_font_shorthand() {
    let d =
        text_doc(r#"<text style="font: 100px serif; stroke: red; stroke-width: 0.5em; stroke-dasharray: 1em, 0.25em; stroke-dashoffset: 0.125em">a</text>"#);
    let stroke = d.flatten()[0].2.stroke.clone().unwrap();
    assert_eq!((stroke.width, stroke.dash), (50.0, Some((vec![100.0, 25.0], 12.5))));
}

#[test]
fn a_tspan_multiplies_the_opacity_around_it() {
    let d = text_doc(r#"<text y="50" opacity="0.5">a<tspan opacity="0.5">b<tspan opacity="0.5">c</tspan></tspan></text>"#);
    assert_eq!(d.flatten().iter().map(|(_, opacity, _)| *opacity).collect::<Vec<_>>(), [0.5, 0.25, 0.125]);
}

#[test]
fn a_tspan_continues_at_the_current_text_position() {
    let whole = ink(r#"<text x="20" y="50">one two</text>"#);
    let d = text_doc(r##"<text x="20" y="50">one<tspan id="b" fill="#ff0000"> two</tspan></text>"##);
    let (parts, shapes) = (inks(&d), d.flatten());
    assert!(close(parts[0].union(parts[1]), whole), "{parts:?} {whole:?}");
    assert!(parts[0].x1 < parts[1].x0);
    assert_eq!((shapes[1].2.name.as_str(), &shapes[1].2.fill), ("b", &Some(Paint::Color([1.0, 0.0, 0.0]))));
    // `dy` moves the position for what follows too.
    let moved = inks(&text_doc(r#"<text x="20" y="50">H<tspan dy="10">H</tspan>H</text>"#));
    assert!((moved[1].y1 - moved[0].y1 - 10.0).abs() < 0.01 && (moved[2].y1 - moved[1].y1).abs() < 0.01, "{moved:?}");
}

#[test]
fn text_anchor_aligns_each_chunk_at_its_own_position() {
    // `H` has the same room on both sides.
    let r = ink(r#"<text x="200" y="50" text-anchor="middle">HOH</text>"#);
    assert!((r.center().x - 200.0).abs() < 0.1, "{r:?}");
    let lines = inks(&text_doc(r#"<text x="200" y="50" text-anchor="middle"><tspan>H</tspan><tspan x="200" dy="1.5em">HHHH</tspan></text>"#));
    assert!(lines.iter().all(|r| (r.center().x - 200.0).abs() < 0.1), "{lines:?}");
    assert!((lines[1].y1 - lines[0].y1 - 24.0).abs() < 0.01, "the second line is 1.5 em lower: {lines:?}");
    let end = ink(r#"<text x="200" y="50" text-anchor="end">HOH</text>"#);
    let start = ink(r#"<text x="200" y="50">HOH</text>"#);
    assert!((200.0 - end.x1 - (start.x0 - 200.0)).abs() < 0.1, "{start:?} {end:?}");
    // Spacing that takes the pen back past the letter: the letter's own position is the end.
    let back = ink(r#"<text x="200" y="50" text-anchor="end" letter-spacing="-50">H</text>"#);
    assert!(close(back, ink(r#"<text x="200" y="50">H</text>"#)), "{back:?}");
}

#[test]
fn right_to_left_text_starts_at_its_right_edge() {
    // (an override, as the bundled fonts have no right-to-left letters)
    let set = |attrs: &str, dx: f64| {
        inks(&text_doc(&format!(r##"<text x="200" y="50" direction="rtl" {attrs}>&#x202e;H<tspan dx="{dx}" fill="#ff0000">O</tspan></text>"##)))
    };
    let plain = set("", 0.0);
    assert!(plain[0].x1 <= 200.0 && plain[0].x1 > 195.0 && plain[1].x1 < plain[0].x0, "{plain:?}");
    // `dx` still moves to the right, and only what follows.
    let moved = set("", 3.0);
    assert!(close(moved[0], plain[0]) && close(moved[1], plain[1] + kurbo::Vec2::new(3.0, 0.0)), "{plain:?} {moved:?}");
    let end = set(r#"text-anchor="end""#, 0.0);
    assert!(end[1].x0 >= 200.0 && end[1].x0 < 205.0 && end[0].x0 > end[1].x1, "{end:?}");
}

#[test]
fn a_position_list_places_characters_one_by_one() {
    let d = text_doc(r#"<text y="50" x="10 60,110" rotate="0 90"><tspan>H</tspan><tspan>H</tspan><tspan>H</tspan><tspan>H</tspan></text>"#);
    let r = inks(&d);
    let upright = r[0];
    assert!(r[1].width() > r[1].height() && upright.height() > upright.width(), "the second is turned: {r:?}");
    assert!((r[2].x0 - r[1].x0 - 50.0).abs() < 0.01, "{r:?}");
    // Past the lists the text runs on, turned as the last angle says.
    assert!(r[3].x0 > r[2].x0 && r[3].x0 - r[2].x0 < 20.0 && r[3].width() > r[3].height(), "{r:?}");
}

#[test]
fn a_mark_stands_over_its_letter() {
    // The circumflex is wider than the letter, and the font raises it over a tall one.
    let [bare, marked] = ["l", "l&#x302;"].map(|text| ink(&format!(r#"<text x="50" y="150" font-size="100">{text}</text>"#)));
    assert!((marked.center().x - bare.center().x).abs() < 1.0, "{marked:?} {bare:?}");
    assert!(marked.y0 < bare.y0 - 15.0 && (marked.y1 - bare.y1).abs() < 0.01, "{marked:?} {bare:?}");
}

#[test]
fn a_letter_turns_with_its_marks_and_without_its_neighbours() {
    let marked = ink(r#"<text x="50" y="50" rotate="90">x&#x302;</text>"#);
    let whole = ink(r#"<text x="50" y="50" transform="rotate(90 50 50)">x&#x302;</text>"#);
    assert!(close(marked, whole), "{marked:?} {whole:?}");
    // (the serif font joins `ffi`)
    let r = inks(&text_doc(r#"<text y="50" font-family="serif"><tspan rotate="90">f</tspan>fi</text>"#));
    assert!(r[0].width() > r[0].height() && r[1].height() > r[1].width(), "{r:?}");
}

#[test]
fn white_space_between_tspans_collapses_unless_preserved() {
    let spaced = "<tspan>a</tspan>\n      <tspan>  b </tspan>\n   ";
    let end = |attrs: &str| ink(&format!("<text y=\"50\" text-anchor=\"end\" {attrs}>\n   {spaced}</text>"));
    assert!(close(end(""), ink(r#"<text y="50" text-anchor="end">a b</text>"#)));
    assert!(end(r#"xml:space="preserve""#).width() > end("").width());
}

#[test]
fn letter_and_word_spacing_widen_text() {
    let plain = ink(r#"<text y="50">ab cd</text>"#);
    let wide = ink(r#"<text y="50" letter-spacing="3" word-spacing="10">ab cd</text>"#);
    assert!((wide.width() - plain.width() - (4.0 * 3.0 + 10.0)).abs() < 0.01, "{plain:?} {wide:?}");
}

#[test]
fn a_gradient_runs_across_the_whole_text() {
    // Letters in elements of their own, and letters joined in one glyph.
    for text in ["I<tspan>I</tspan><tspan>I</tspan>", r#"<tspan font-family="serif">ffi</tspan>"#] {
        let d = text_doc(&format!(
            r##"<linearGradient id="g"><stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/></linearGradient>
               <text x="0" y="150" font-size="100" fill="url(#g)">{text}</text>"##
        ));
        let img = rasterize(&d, 400, 200, 1.0);
        let solid: Vec<_> = (0..400).map(|x| px(&img, x, 120)).filter(|c| c[3] > 0.99).collect();
        let [first, middle, last] = [0, solid.len() / 2, solid.len() - 1].map(|i| solid[i]);
        assert!(first[0] > middle[0] && middle[0] > last[0] && last[2] > middle[2] && middle[2] > first[2], "{text}: {first:?} {middle:?} {last:?}");
    }
}

#[test]
fn a_family_without_a_bold_face_is_emboldened() {
    let set = |style: &str, text: &str| inks(&text_doc(&format!(r#"<text y="50" font-family="serif" style="{style}">{text}</text>"#)));
    assert!(set("font-weight: bold", "l")[0].width() > set("", "l")[0].width());
    let mixed = set("font-weight: bold", r#"l<tspan font-style="italic">l</tspan>"#);
    let italic = set("font: italic bold 16px serif", "l")[0];
    assert!((mixed[1].width() - italic.width()).abs() < 0.01 && mixed[0].width() < italic.width(), "{mixed:?} {italic:?}");
}

#[test]
fn text_features_that_are_not_applied_are_named() {
    let d = text_doc(
        r##"<path id="p" d="M0 50 H400"/><text writing-mode="tb" y="50">a<textPath href="#p">b</textPath><tspan style="text-decoration: none">c</tspan></text>
           <text y="50" font-family="No Such Family">d</text>"##,
    );
    assert_eq!(d.skipped, ["textPath", "writing-mode", "font-family"]);
    assert_eq!(d.flatten().len(), 4, "the path, `a`, `c` and `d`");
    assert!(text_doc(r#"<text y="50" font-family="No Such Family, sans-serif">e</text>"#).skipped.is_empty(), "one of the list is there");
}

#[test]
fn absurd_text_values_do_not_draw_non_finite_shapes() {
    for attrs in
        [r#"font-size="1e300""#, r#"font-size="1e-300""#, r#"font-size="0""#, r#"font-size="-5""#, r#"x="1e308" dx="1e308""#, r#"letter-spacing="1e308""#]
    {
        let d = text_doc(&format!("<text y=\"50\" {attrs}>ab<tspan dx=\"NaN\" rotate=\"1e308\">cd</tspan></text>"));
        assert!(inks(&d).iter().all(kurbo::Rect::is_finite), "{attrs}");
    }
    let a = ink(r#"<text y="50">a</text>"#);
    for attrs in [r#"letter-spacing="1e308""#, r#"dx="0 1e308""#, r#"dy="0 1e308""#, r#"rotate="0 1e308""#] {
        let first = ink(&format!("<text y=\"50\" {attrs}>ab</text>"));
        assert!(close(first.intersect(a), a), "the letter before it stays with {attrs}: {first:?}");
    }
}

#[test]
fn text_is_drawn_or_refused_but_never_disappears() {
    let nested = format!(r#"<text y="50">{}a{}</text>"#, "<tspan>".repeat(100), "</tspan>".repeat(100));
    assert_eq!(text_doc(&nested).flatten().len(), 1);
    // Too many letters to lay out, and too many copies of a dash list, a paint reference or a name.
    let letters = format!("<text>{}</text>", "a".repeat(crate::text::MAX_TEXT_WORK / 256));
    let (long, copies) = ("x".repeat(1 << 20), MAX_RETAINED / (1 << 17) + 1);
    let dashes = format!(r#"<text stroke-dasharray="{}">{}</text>"#, "1 ".repeat(1 << 17), "<tspan>a</tspan>".repeat(copies));
    let paints = format!(r#"<text fill="url(#{long})">{}</text>"#, "<tspan>a</tspan>".repeat(copies));
    let names = format!(r##"<defs><g id="g"><text id="{long}">a</text></g></defs>{}"##, r##"<use href="#g"/>"##.repeat(copies));
    for body in [letters, dashes, paints, names] {
        assert!(parse(format!("<svg xmlns='http://www.w3.org/2000/svg'>{body}</svg>").as_bytes()).is_err(), "{}…", &body[..40]);
    }
}

#[test]
fn a_bounding_box_paint_looks_the_same_in_user_space() {
    for units in ["objectBoundingBox", "userSpaceOnUse"] {
        for content in ["objectBoundingBox", "userSpaceOnUse"] {
            let scale = |u: &str, boxed: f64, user: f64| if u == "objectBoundingBox" { boxed } else { user };
            // The circle stands at the box's corner, where a tile starts, in the content's own units.
            let (w, r, cx, cy) = (scale(units, 0.27, 21.5), scale(content, 0.1, 8.0), scale(content, 0.0, 10.0), scale(content, 0.0, 20.0));
            let mut d = text_doc(&format!(
                r##"<pattern id="p" patternUnits="{units}" patternContentUnits="{content}" width="{w}" height="{w}" patternTransform="rotate(20)">
                      <circle cx="{cx}" cy="{cy}" r="{r}" fill="#ff0000"/></pattern>
                    <rect x="10" y="20" width="80" height="60" fill="url(#p)"/>"##
            ));
            let inside = |d: &Doc| {
                let img = rasterize(d, 400, 200, 1.0);
                (20..80).flat_map(|y| (10..90).map(move |x| (x, y))).map(|(x, y)| px(&img, x, y)[3]).collect::<Vec<_>>()
            };
            let want = inside(&d);
            let Some(Node::Shape(s)) = d.root.children.last_mut() else { panic!("a shape") };
            s.fill = s.fill.take().map(|p| crate::text::in_user_space(p, kurbo::Rect::new(10.0, 20.0, 90.0, 80.0)));
            // The paint stays in place on a shape with another box.
            s.geom = Geom::Rect { x: 0.0, y: 0.0, w: 400.0, h: 200.0, rx: 0.0, ry: 0.0 };
            let off: f32 = want.iter().zip(inside(&d)).map(|(a, b)| (a - b).abs()).sum();
            let ink: f32 = want.iter().sum();
            assert!(off < 0.01 * ink, "{units}, {content}: {off} of {ink}");
        }
    }
}
