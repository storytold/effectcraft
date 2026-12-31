use std::sync::Weak;

use effectcraft_engine::project::Project;

use egui::Vec2;

use super::{EffectcraftApp, LayerId, Mat3, Pos2, Rect, Tick, Tool, ViewerMap, ov, vec2};

/// How far (degrees) a turn goes for each point of the pointer's travel once its drag has wrapped
/// round the screen: as far as going round the centre 200 points out.
const WRAPPED_PACE: f64 = 180.0 / (200.0 * std::f64::consts::PI);
/// The travel (points) over which a wrapped drag comes up to that pace: at the screen's edge, far
/// from the centre, the turn had all but stopped.
const WRAPPED_START: f64 = 250.0;
/// A wrap takes the drag at least this far (points) along its axis.
const WRAP_MIN: f32 = 16.0;
/// A turn this far (degrees) one way is meant; less is the hand's drift.
const CLEAR_TURN: f64 = 10.0;

/// The stretch (points) of the pointer's way that tells whether it goes round the centre or away from it.
const STRETCH: f32 = 60.0;

/// The turn of a drag that rotates something about a point: summed step by step, so it counts on
/// past a full revolution. A step is the angle the pointer went round the point, also on the drag's
/// continuous line past the screen's edge (`pointer_wrap`) for a hand that goes round and round.
/// A hand that pulls away over the edge has no such angle to follow: the pointer gets a screen
/// further from the point with every wrap, so the turn all but stopped, and where the pointer is
/// drawn it passes the point on either side, so the turn went back and forth. Such a pull makes the
/// drag a slider until the button is let go: on the way it left the screen the turn goes on as it
/// went, and back it goes back.
#[derive(Clone, Copy, Debug)]
pub(super) struct Turn {
    /// What the drag turns about (screen points).
    centre: Pos2,
    /// The pointer on the last frame (screen points, on the drag's continuous line).
    last: Pos2,
    /// The pointer's last [`STRETCH`]: which way it went, and how much further from the centre.
    heading: Vec2,
    out: f32,
    /// The turn so far (degrees, as it goes on screen: positive is clockwise).
    pub(super) turned: f64,
    /// Where the turn last clearly changed its way, and the furthest it has gone since.
    leg: [f64; 2],
    slider: Option<Slider>,
}

/// A wrapped drag's turn, by how far the pointer has gone rather than round what.
#[derive(Clone, Copy, Debug)]
struct Slider {
    /// The turn it began at, and the way it goes on from there: 1 or −1.
    start: f64,
    way: f64,
    /// Which way is on, along x and y: the way the drag first wrapped there, zero before it has.
    on: Vec2,
    /// How far on the pointer is from where the slider began (points; back is negative).
    travel: f64,
}

impl Slider {
    fn turned(&self) -> f64 {
        let far = self.travel.abs();
        let points = if far < WRAPPED_START { far * far / (2.0 * WRAPPED_START) } else { far - WRAPPED_START / 2.0 };
        self.start + self.way * WRAPPED_PACE * points * self.travel.signum()
    }
}

impl Turn {
    /// The turn about `centre` of a drag whose first step starts at `from`.
    pub(super) fn new(centre: Pos2, from: Pos2) -> Self {
        Self { centre, last: from, heading: Vec2::ZERO, out: 0.0, turned: 0.0, leg: [0.0; 2], slider: None }
    }

    /// The pointer's step to `to`; `wrapped` is how far the drag has wrapped
    /// (`pointer_wrap::wrapped_by`) and `angle` the angle (degrees) the pointer goes round the
    /// centre between two screen points. Nothing is added for a position or an angle that is not a
    /// number.
    pub(super) fn step(&mut self, to: Pos2, wrapped: Vec2, angle: impl FnOnce(Pos2, Pos2) -> f64) {
        if !to.is_finite() {
            return;
        }
        let by = to - self.last;
        let keep = (-by.length() / STRETCH).exp();
        self.heading = self.heading * keep + by;
        self.out = self.out * keep + to.distance(self.centre) - self.last.distance(self.centre);
        // More away from the centre than round it, and not by a point or two as the hand settles.
        let pulls_away = self.out > (0.6 * self.heading.length()).max(STRETCH / 4.0);
        let side = |d: f32| if d.abs() < WRAP_MIN { 0.0 } else { d.signum() };
        let side = Vec2::new(side(wrapped.x), side(wrapped.y));
        if self.slider.is_none() && pulls_away && side != Vec2::ZERO {
            self.slider = Some(Slider { start: self.turned, way: self.way(side), on: side, travel: 0.0 });
        }
        if let Some(slider) = &mut self.slider {
            for axis in 0..2 {
                if slider.on[axis] == 0.0 {
                    slider.on[axis] = side[axis];
                }
            }
            // One axis's worth of a step along both: the pace stays when the second axis wraps.
            let (x, y) = (by.x * slider.on.x, by.y * slider.on.y);
            let on = if x * y > 0.0 { if x.abs() > y.abs() { x } else { y } } else { x + y };
            slider.travel += f64::from(on);
            self.turned = slider.turned();
        } else {
            let angle = angle(self.last, to);
            if angle.is_finite() {
                self.turned += angle;
                self.follow_leg();
            }
        }
        self.last = to;
    }

    fn follow_leg(&mut self) {
        let [from, peak] = self.leg;
        if (self.turned - from).abs() > (peak - from).abs() && (self.turned - from) * (peak - from) >= 0.0 {
            self.leg[1] = self.turned;
        } else if (self.turned - peak).abs() >= CLEAR_TURN {
            self.leg = [peak, self.turned];
        }
    }

    /// The way the turn goes on when the drag leaves the screen on `side`: as it last clearly went,
    /// else, for a pull straight out from the centre, up to the right or down and down to the left or up.
    fn way(&self, side: Vec2) -> f64 {
        let went = self.leg[1] - self.leg[0];
        if went.abs() >= CLEAR_TURN {
            went.signum()
        } else if side.x + side.y < 0.0 || (side.x + side.y == 0.0 && side.x < 0.0) {
            -1.0
        } else {
            1.0
        }
    }
}

/// What a drag in the viewer is doing.
#[derive(Clone, Debug)]
pub(super) enum Gesture {
    /// Per layer: start position and the parent-space change per comp pixel of drag in x and y.
    Move {
        layers: Vec<(LayerId, [f64; 3], [f64; 3], [f64; 3])>,
        start: [f64; 2],
        /// The grabbed layer's feature nearest the pointer (comp px at the start): it snaps.
        snap_src: Option<[f64; 2]>,
        /// Applied comp-space delta and the project snapshot that owns it, when moving the whole path.
        applied_path: Option<([f64; 2], Weak<Project>)>,
    },
    /// A light source or its Point of Interest dragged in its camera-facing plane.
    Light {
        layer: LayerId,
        path: &'static str,
        start: [f64; 2],
        initial: [f64; 3],
        ax: [f64; 3],
        ay: [f64; 3],
    },
    Camera {
        tool: Tool,
        /// Where the drag began (comp pixels): the cursor variants' point is under it.
        cursor: [f64; 2],
        /// The world point the tool turns about / pans at / dollies towards, once resolved.
        pivot: Option<[f64; 3]>,
    },
    /// A bounding-box handle: scales about the anchor point so the grabbed point follows the
    /// pointer (corners both axes, edges one, Shift keeps the proportions), relative to the layer
    /// as the drag began; the handle snaps.
    Scale {
        layer: LayerId,
        start_scale: [f64; 3],
        /// The grabbed point relative to the anchor, in layer pixels.
        start_local: [f64; 2],
        /// The handle's point relative to the anchor, in layer pixels.
        handle: [f64; 2],
        anchor: [f64; 2],
        axes: [bool; 2],
        /// Layer pixels → comp as the drag began, and its inverse.
        l2c: Mat3,
        inv: Mat3,
        /// The other selected layers and their scales as the drag began: they scale by the same
        /// ratio about their own anchor points, as in After Effects (#491).
        others: Vec<(LayerId, [f64; 3])>,
    },
    Rotate {
        layer: LayerId,
        /// The anchor where it shows, in comp pixels, not screen points, so zooming mid-drag
        /// doesn't turn it.
        pivot: [f64; 2],
        /// −1 when the layer's value runs opposite to the pointer (see `rotation_sign`).
        sign: f64,
        /// The turn so far: it keeps counting past a full revolution in either direction (After
        /// Effects: 1x +0.0°, −1x −90.0°…) instead of wrapping at ±180°.
        turn: Turn,
        start_rot: f64,
        /// The other selected layers, their rotations and turn direction relative to this layer
        /// (−1 when one parent is flipped): they turn by the same angle on screen.
        others: Vec<(LayerId, f64, f64)>,
    },
    Anchor {
        layer: LayerId,
        start_anchor: [f64; 3],
        start_pos: [f64; 3],
        start: [f64; 2],
        inv: Mat3,
        l2p: Mat3,
        /// The layer's own snap targets as the drag began (its box and path vertices).
        own: Vec<effectcraft_engine::viewer::SnapTarget>,
        /// Alt held as the drag began: the anchor point moves alone, so the layer shifts.
        anchor_only: bool,
    },
    Pan {
        start_pan: [f32; 2],
    },
    Create {
        tool: Tool,
        start: [f64; 2],
    },
    Marquee {
        start: Pos2,
    },
    /// Dragging selected mask / shape path vertices: press point, the grabbed vertex (comp px,
    /// it snaps), the comp-space move applied so far and comp → path space.
    Vertices {
        start: [f64; 2],
        src: [f64; 2],
        applied: [f64; 2],
        inv: Mat3,
        layer: LayerId,
    },
    /// Dragging a vertex's Bezier tangent (both sides symmetric unless the press was Alt: `one_side`,
    /// fixed at press like the pointer's glyph, so Alt pressed or released mid-drag changes nothing).
    Tangent {
        layer: LayerId,
        mask: u64,
        index: usize,
        out: bool,
        vertex: [f64; 2],
        inv: Mat3,
        one_side: bool,
    },
    /// Dragging a Puppet pin (comp → layer matrix inverse). `place`: a Starch or Overlap pin this
    /// drag placed, which goes on the mesh under the release point (as a click there would).
    /// `made_mesh`: the mesh the press made for that pin, removed if the pin leaves it empty.
    PuppetPin {
        layer: LayerId,
        pin: u64,
        inv: Mat3,
        place: bool,
        made_mesh: Option<u64>,
    },
    /// Rotating an Advanced / Bend pin by its ring: the pin's screen centre, the turn of this drag
    /// and the rotation as it began (°).
    PuppetRotate {
        layer: LayerId,
        pin: u64,
        center: Pos2,
        turn: Turn,
        rotation: f64,
    },
    /// Scaling an Advanced / Bend pin by its square: the pin's screen centre, the press distance
    /// from it and the scale at the press (1 = 100 %).
    PuppetScale {
        layer: LayerId,
        pin: u64,
        center: Pos2,
        start: f32,
        scale: f64,
    },
    /// Puppet tools: a marquee selecting pins (dragged outside the layer's art, or Alt-dragged).
    PinMarquee {
        start: Pos2,
    },
    /// Object Matte tool: a box around the object (screen point where the drag began).
    ObjectMatteBox {
        start: Pos2,
    },
    /// Puppet tool Record mode (⌘/Ctrl-drag a pin): the drag is sampled in real time (seconds
    /// since it began, effect space) and becomes keyframes on release (`puppet.recordPin`); the
    /// current time runs along while recording.
    PuppetRecord {
        layer: LayerId,
        pin: u64,
        /// Other selected pins of the layer, moving with the dragged one.
        others: Vec<u64>,
        inv: Mat3,
        began: f64,
        cti: Tick,
        samples: Vec<(f64, [f64; 2])>,
    },
    /// Pen tool: pulling the tangents of the vertex just placed.
    Pen {
        layer: LayerId,
        mask: u64,
        index: usize,
        vertex: [f64; 2],
        inv: Mat3,
        press: Pos2,
    },
    /// Dragging a track point's feature/search region, a corner or its attach point.
    Track {
        layer: LayerId,
        tracker: u64,
        drag: crate::panels::tracker::Drag,
    },
    /// A Liquify brush stroke (Selection tool while a Liquify effect is selected, #4719): its
    /// points in comp space. On release they move into mesh space (the layer's comp → effect
    /// mapping, then − Distortion Mesh Offset, both evaluated then) and `liquify.stroke`
    /// applies them. `state` is the project state the drag began in: undo, redo or any edit
    /// during the drag changes it, and the stroke is then dropped, as the effect it names may be
    /// a replacement that took the same uid.
    Liquify {
        layer: LayerId,
        effect: u64,
        state: u64,
        points: Vec<[f64; 2]>,
    },
    /// Motion paths, free transform, Mask Feather, guides and the region of interest
    /// (`viewer_overlays`).
    Overlay(ov::Drag),
}

/// Pen tool path in progress: (layer, mask uid).
pub(super) fn pen_id() -> egui::Id {
    egui::Id::unique("viewer-pen")
}

pub(super) const HANDLE: f32 = 7.0;

/// How close (screen points) the pointer must be to a path vertex or tangent handle to grab it.
const VERTEX_GRAB: f32 = 6.0;

/// The reach of a path vertex at `pos` (#1042): a vertex marker sitting under, or just beside, a
/// bounding-box handle would lose the press to the handle (the handle reaches further than the
/// vertex), so wherever a box handle is in range the vertex reaches as far as the handle does.
/// Vertices then win in the handle's whole zone, as in After Effects.
pub(super) fn vertex_grab_radius(pos: Pos2, handles: impl IntoIterator<Item = Pos2>) -> f32 {
    if handles.into_iter().any(|h| h.distance(pos) < HANDLE + 2.0) { HANDLE + 2.0 } else { VERTEX_GRAB }
}

impl Gesture {
    /// Whether the drag carries on when the pointer reaches the edge of the screen (the pointer
    /// reappears on the opposite side). True only for the listed gestures: Move, Scale, Rotate,
    /// Anchor, Pan and Camera. Every other gesture (a drawn shape, a marquee, a vertex, a pin, the
    /// Pen, the puppet rotate and scale, and overlay drags such as free transform) keeps stopping
    /// at the edge.
    pub(super) fn follows_a_wrapped_pointer(&self) -> bool {
        matches!(
            self,
            Gesture::Move { .. } | Gesture::Scale { .. } | Gesture::Rotate { .. } | Gesture::Anchor { .. } | Gesture::Pan { .. } | Gesture::Camera { .. }
        )
    }
}

/// Shown when a Roto Brush tool is used in the Composition panel (#753).
pub(super) const ROTO_HINT: &str = "The Roto Brush works in the Layer panel. Double-click the layer to open it.";

/// Region of interest handles on screen: corners (0–3, clockwise from top-left) then edge
/// midpoints (4 top, 5 right, 6 bottom, 7 left).
pub(super) fn roi_handles(r: Rect) -> [Pos2; 8] {
    [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.center_top(), r.right_center(), r.center_bottom(), r.left_center()]
}

/// A drag starting on a region of interest handle: the ROI redrawn from the opposite corner (or
/// edge, with the other axis kept).
pub(super) fn roi_drag(app: &EffectcraftApp, map: &ViewerMap, comp_rect: Rect, zoom: f32, press: Pos2) -> Option<ov::Drag> {
    let [rx, ry, rw, rh] = app.session.state.region_of_interest?;
    let r = Rect::from_min_size(comp_rect.min + vec2(rx as f32 * zoom, ry as f32 * zoom), vec2(rw as f32 * zoom, rh as f32 * zoom));
    let i = roi_handles(r).iter().position(|h| h.distance(press) < 6.0)?;
    let (x0, y0, x1, y1) = (rx, ry, rx + rw, ry + rh);
    let _ = map;
    Some(match i {
        0 => ov::Drag::Roi { start: [x1, y1], keep: [None, None] },
        1 => ov::Drag::Roi { start: [x0, y1], keep: [None, None] },
        2 => ov::Drag::Roi { start: [x0, y0], keep: [None, None] },
        3 => ov::Drag::Roi { start: [x1, y0], keep: [None, None] },
        4 => ov::Drag::Roi { start: [x1, y1], keep: [Some(x0), None] },
        5 => ov::Drag::Roi { start: [x0, y0], keep: [None, Some(y1)] },
        6 => ov::Drag::Roi { start: [x0, y0], keep: [Some(x1), None] },
        _ => ov::Drag::Roi { start: [x1, y0], keep: [None, Some(y1)] },
    })
}
