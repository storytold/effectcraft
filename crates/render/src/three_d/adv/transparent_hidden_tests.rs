//! #5833: in Advanced 3D, a transparent fragment that a later one at alpha 1 covers is never seen, so it is not shaded.
//! The picture stays the same: over `c + d * (1 - alpha)` a fragment at alpha 1 replaces what is under it.

use super::raster;
use super::scene::{Material, Scene, Vertex};

const W: u32 = 40;
const H: u32 = 30;

/// A card: its rectangle in pixels, its camera depth, its colour, and whether it is "Shadows only".
struct Card {
    rect: [f32; 4],
    z: f32,
    color: [f32; 4],
    shadows_only: bool,
}

fn card(rect: [f32; 4], z: f32, color: [f32; 4]) -> Card {
    Card { rect, z, color, shadows_only: false }
}

const FULL: [f32; 4] = [0.0, 0.0, W as f32, H as f32];
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// Unlit transparent-pass cards (alpha mode Blend, as a layer with one transparent pixel is), drawn in the given order,
/// seen by an orthographic camera mapping world x/y straight to raster pixels.
fn cards(list: &[Card]) -> Scene {
    let mut s = Scene { width: W, height: H, ssaa: 1, linear_io: true, ..Scene::default() };
    // clip: x → 2x/w − 1, y → 1 − 2y/h, z: depth 0..1000 → 1..0 (nearer = larger).
    s.clip = [[2.0 / W as f32, 0.0, 0.0, -1.0], [0.0, -2.0 / H as f32, 0.0, 1.0], [0.0, 0.0, -0.001, 1.0], [0.0, 0.0, 0.0, 1.0]];
    s.view = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
    s.ortho = true;
    s.cam_fwd = [0.0, 0.0, 1.0];
    for c in list {
        let m = s.materials.len() as u32;
        s.materials.push(Material { base: c.color, unlit: true, double_sided: true, alpha_mode: 2, shadows_only: c.shadows_only, ..Material::default() });
        let b = s.vertices.len() as u32;
        let r = c.rect;
        for (x, y) in [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])] {
            s.vertices.push(Vertex { pos: [x, y, c.z], normal: [0.0, 0.0, -1.0], uv: [0.0; 2], tangent: [1.0, 0.0, 0.0, 1.0], material: m });
        }
        s.indices.extend([b, b + 2, b + 1, b, b + 3, b + 2]);
    }
    assert!(s.materials.iter().all(Material::transparent), "every card is in the transparent pass");
    s.opaque_count = 0;
    s
}

fn px(t: &raster::Target, x: usize, y: usize) -> [f32; 4] {
    t.color[y * W as usize + x]
}

const PIXELS: usize = (W * H) as usize;

#[test]
fn a_card_at_alpha_one_hides_the_cards_drawn_before_it() {
    let t = raster::render(&cards(&[card(FULL, 500.0, RED), card(FULL, 300.0, GREEN), card(FULL, 100.0, BLUE)]));
    assert!(t.color.iter().all(|&c| c == BLUE), "the front card is all there is to see");
    assert_eq!(t.transparent_shaded, PIXELS, "only the front card is shaded");
}

#[test]
fn only_the_covered_part_of_a_card_behind_is_skipped() {
    let left = [0.0, 0.0, W as f32 / 2.0, H as f32];
    let t = raster::render(&cards(&[card(FULL, 500.0, RED), card(left, 100.0, BLUE)]));
    assert_eq!(px(&t, 5, 5), BLUE);
    assert_eq!(px(&t, 35, 5), RED, "the card behind shows where the front one ends");
    assert_eq!(t.transparent_shaded, PIXELS, "the red card's right half and the blue card");
}

#[test]
fn a_card_that_is_not_fully_opaque_still_shows_the_ones_behind() {
    let half_blue = [0.0, 0.0, 1.0, 0.5];
    let t = raster::render(&cards(&[card(FULL, 500.0, RED), card(FULL, 100.0, half_blue)]));
    // Premultiplied: the blue at half over the red.
    assert_eq!(px(&t, 20, 15), [0.5, 0.0, 0.5, 1.0]);
    assert_eq!(t.transparent_shaded, 2 * PIXELS, "nothing hides the red card");
}

#[test]
fn a_shadows_only_card_never_hides_the_ones_behind() {
    let shadow = Card { shadows_only: true, ..card(FULL, 100.0, BLUE) };
    let with = raster::render(&cards(&[card(FULL, 500.0, RED), shadow]));
    assert_eq!(with.transparent_shaded, 2 * PIXELS, "its alpha comes from the shadow, not from its own pixels");
    assert_eq!(px(&with, 20, 15), RED, "with no light to cast a shadow, it adds nothing over the red card");
}

#[test]
fn a_card_above_alpha_one_does_not_hide_the_ones_behind() {
    // Alpha is not clamped: over `c + d * (1 - alpha)` the card behind still counts, with a negative weight.
    let bright = [0.0, 0.0, 1.0, 1.25];
    let t = raster::render(&cards(&[card(FULL, 500.0, RED), card(FULL, 100.0, bright)]));
    assert_eq!(px(&t, 20, 15), [-0.25, 0.0, 1.25, 1.0]);
    assert_eq!(t.transparent_shaded, 2 * PIXELS, "nothing is skipped");
}
