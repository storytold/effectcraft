use std::sync::Weak;

use effectcraft_engine::project::Project;

use super::{EffectcraftApp, LayerId, Mat3, Pos2, Rect, Tick, Tool, ViewerMap, ov, vec2};

/// What a drag in the viewer is doing.
#[derive(Clone, Debug)]
pub(super) enum Gesture {
    /// Per layer: start position and the parent-space change per comp pixel of drag in x and y.
    Move {
        layers: Vec<(LayerId, [f64; 3], [f64; 3], [f64; 3])>,
        start: [f64; 2],
        /// The grabbed layer's feature nearest the pointer (comp px at the start): it snaps.
        snap_src: Option<[f64; 2]>,
        /// The layer the button went down on: an axis key moves the layers along its axis. It is not
        /// among `layers` when a parent it follows is.
        grabbed: LayerId,
        /// Started on a gizmo arrow: the drag stays on that arrow's axis, and X, Y and Z are no
        /// axis keys in it.
        on_arrow: bool,
        /// The Position change applied to each layer and the project snapshot that owns it, when
        /// moving the whole path. (A change and not the pointer's travel: an axis key pressed or let
        /// go during the drag changes what the same travel moves.)
        applied_path: Option<(Vec<[f64; 3]>, Weak<Project>)>,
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
        /// The pointer's angle about the pivot on the last frame (degrees, as atan2 gives it).
        last_angle: f64,
        /// The turn so far, summed frame by frame so it keeps counting past a full revolution in
        /// either direction (After Effects: 1x +0.0°, −1x −90.0°…) instead of wrapping at ±180°.
        turned: f64,
        start_rot: f64,
        /// The other selected layers, their rotations and turn direction relative to this layer
        /// (−1 when one parent is flipped): they turn by the same angle on screen.
        others: Vec<(LayerId, f64, f64)>,
    },
    /// A rotation ring of the 3D gizmo (`gizmo3d`): turns X Rotation (`axis` 0), Y Rotation (1)
    /// or Rotation (2, Z) of `layer` by the angle the pointer goes round the anchor point in the
    /// ring's own plane, and the same property of `others` with it.
    RotateAxis {
        layer: LayerId,
        axis: usize,
        /// The anchor point where it shows, in comp pixels, as for [`Gesture::Rotate`].
        pivot: [f64; 2],
        /// The pointer on the last frame, in comp pixels, and its angle round the anchor point in
        /// the ring's plane (not a number where no point of the plane in front of the camera
        /// shows there).
        last: [f64; 2],
        last_angle: f64,
        turned: f64,
        /// The Rotation as the drag began.
        start: f64,
        /// The other selected layers that turn too, their value of the same property as the drag
        /// began and their turn direction relative to this layer (−1 when it runs the other way on
        /// screen).
        others: Vec<(LayerId, f64, f64)>,
        /// The ring's plane seen from the view (`gizmo3d::PartKind::Ring`): takes a comp pixel to
        /// the point of the plane it shows.
        plane: [[f64; 3]; 3],
        /// Within this many comp pixels of the pivot the turn waits (the ring's middle): a step
        /// of the pointer into or across it adds nothing.
        free: f64,
    },
    /// A scale handle of the 3D gizmo: scales axis `axis` (Shift: all three) by 1 + the pointer's
    /// travel along `dir` (its unit direction on screen) / 72 points, never by less than 0.01 (a
    /// hundredth of its Scale as the drag began); an axis at 0 grows from 0 instead.
    ScaleAxis {
        layer: LayerId,
        axis: usize,
        start_scale: [f64; 3],
        dir: [f32; 2],
        /// Where the button went down (screen points): the travel is counted from here, so the
        /// frame of the release, which has the pointer's place but no total drag, counts too.
        press: Pos2,
        /// The other selected layers that scale too, and their Scale as the drag began.
        others: Vec<(LayerId, [f64; 3])>,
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
    /// Rotating an Advanced / Bend pin by its ring: the pin's screen centre, the pointer's last
    /// angle (radians) and the rotation so far (°, accumulated so it can pass a full turn).
    PuppetRotate {
        layer: LayerId,
        pin: u64,
        center: Pos2,
        last: f32,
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
    /// the 3D gizmo's rings and scale handles (RotateAxis, ScaleAxis), Anchor, Pan and Camera.
    /// Every other gesture (a drawn shape, a marquee, a vertex, a pin, the Pen, the puppet rotate
    /// and scale, and overlay drags such as free transform) keeps stopping at the edge.
    pub(super) fn follows_a_wrapped_pointer(&self) -> bool {
        matches!(
            self,
            Gesture::Move { .. }
                | Gesture::Scale { .. }
                | Gesture::Rotate { .. }
                | Gesture::RotateAxis { .. }
                | Gesture::ScaleAxis { .. }
                | Gesture::Anchor { .. }
                | Gesture::Pan { .. }
                | Gesture::Camera { .. }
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
