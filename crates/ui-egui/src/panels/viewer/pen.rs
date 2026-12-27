use super::gesture::{pen_id, vertex_grab_radius};
use super::{EvalCtx, LayerId, Pos2, VertexHit, ViewerMap, gv2, ov};
use crate::icons::Icon;
use effectcraft_engine::project::Comp;
use effectcraft_engine::{KeyRef, Session, VertexRef};
use std::sync::Arc;

const CLOSE_REACH: f32 = 8.0;
const RESUME_REACH: f32 = 8.0;
const MOTION_KEY_REACH: f32 = 6.0;
const SEGMENT_REACH: f32 = 5.0;

pub(super) const INTERRUPTED: &str = "The project or selection changed during the Pen edit, so the Pen stopped.";
pub(super) const LOCKED_POINTS: &str = "Some selected points are on a locked mask. Unlock it to move them with the Pen.";

#[derive(Clone, Copy)]
pub(super) enum PenHit {
    CloseCurrent(Option<VertexHit>),
    Tangent(VertexHit),
    Vertex { hit: VertexHit, open_end: bool },
    MotionTangent,
    MotionKey(ov::KeyHit),
    Segment { layer: LayerId, mask: u64, segment: usize, t: f64 },
    MotionFrame(ov::PathFrame),
    Empty,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PenMod {
    None,
    Alt,
    Command,
    Shift,
}

impl From<egui::Modifiers> for PenMod {
    fn from(m: egui::Modifiers) -> Self {
        if m.command {
            PenMod::Command
        } else if m.alt {
            PenMod::Alt
        } else if m.shift {
            PenMod::Shift
        } else {
            PenMod::None
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum PenAction {
    NewPath,
    Append,
    Close,
    InsertVertex { layer: LayerId, mask: u64, segment: usize, t: f64 },
    AddMotionKey(ov::PathFrame),
    SelectMoveVertex { hit: VertexHit, toggle: bool, resume: bool },
    ConvertVertex(VertexHit),
    DeleteVertex(VertexHit),
    DragTangent { hit: VertexHit, one_side: bool },
    MotionKey { key: ov::KeyHit, add: bool },
    ConvertMotionKey(ov::KeyHit),
    DeleteMotionKey(ov::KeyHit),
    DragMotionTangent,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PenCursor {
    Glyph(Icon),
    System(egui::CursorIcon),
}

pub(super) fn action(hit: PenHit, drawing: bool, m: PenMod) -> PenAction {
    match (hit, drawing, m) {
        (PenHit::Vertex { hit, .. } | PenHit::CloseCurrent(Some(hit)), _, PenMod::Alt) => PenAction::ConvertVertex(hit),
        (PenHit::Vertex { hit, .. } | PenHit::CloseCurrent(Some(hit)), _, PenMod::Command) => PenAction::DeleteVertex(hit),
        (PenHit::CloseCurrent(_), ..) => PenAction::Close,
        (_, true, _) => PenAction::Append,
        (PenHit::Tangent(hit), false, m) => PenAction::DragTangent { hit, one_side: m == PenMod::Alt },
        (PenHit::Vertex { hit, open_end }, false, m) => PenAction::SelectMoveVertex { hit, toggle: m == PenMod::Shift, resume: open_end && m == PenMod::None },
        (PenHit::MotionTangent, false, _) => PenAction::DragMotionTangent,
        (PenHit::MotionKey(key), false, PenMod::Alt) if key.converts() => PenAction::ConvertMotionKey(key),
        (PenHit::MotionKey(key), false, PenMod::Command) => PenAction::DeleteMotionKey(key),
        (PenHit::MotionKey(key), false, m) => PenAction::MotionKey { key, add: m == PenMod::Shift },
        (PenHit::Segment { layer, mask, segment, t }, false, _) => PenAction::InsertVertex { layer, mask, segment, t },
        (PenHit::MotionFrame(f), false, _) => PenAction::AddMotionKey(f),
        (PenHit::Empty, false, _) => PenAction::NewPath,
    }
}

impl PenAction {
    pub(super) fn cursor(&self) -> PenCursor {
        match self {
            PenAction::NewPath | PenAction::Append | PenAction::Close => PenCursor::Glyph(Icon::Pen),
            PenAction::InsertVertex { .. } | PenAction::AddMotionKey(_) => PenCursor::Glyph(Icon::PenAdd),
            PenAction::ConvertVertex(_) | PenAction::ConvertMotionKey(_) | PenAction::DragTangent { one_side: true, .. } => PenCursor::Glyph(Icon::PenConvert),
            PenAction::DeleteVertex(_) | PenAction::DeleteMotionKey(_) => PenCursor::Glyph(Icon::PenDelete),
            PenAction::SelectMoveVertex { .. }
            | PenAction::DragTangent { one_side: false, .. }
            | PenAction::MotionKey { .. }
            | PenAction::DragMotionTangent => PenCursor::System(egui::CursorIcon::Move),
        }
    }
}

pub(super) fn action_id() -> egui::Id {
    egui::Id::unique("viewer-pen-action")
}

#[derive(Clone)]
pub(super) struct PenGuard {
    /// The active comp, held so that an edit to it copies it (`Arc::make_mut`) and changes its
    /// pointer. The project-wide revision is not used: background jobs, footage reloads and
    /// render-queue updates move it without touching the comp the Pen edits.
    comp: Option<Arc<Comp>>,
    layers: Vec<LayerId>,
    vertices: Vec<VertexRef>,
    keys: Vec<KeyRef>,
}

impl PenGuard {
    fn of(s: &Session) -> Self {
        Self {
            comp: s.active_comp_arc(),
            layers: s.state.selected_layers.clone(),
            vertices: s.state.selected_vertices.clone(),
            keys: s.state.selected_keys.clone(),
        }
    }
}

impl PartialEq for PenGuard {
    fn eq(&self, other: &Self) -> bool {
        let same_comp = match (&self.comp, &other.comp) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        same_comp && self.layers == other.layers && self.vertices == other.vertices && self.keys == other.keys
    }
}

pub(super) fn guard_id() -> egui::Id {
    egui::Id::unique("viewer-pen-guard")
}

pub(super) fn arm(ctx: &egui::Context, s: &Session) {
    ctx.data_mut(|d| d.insert_temp(guard_id(), PenGuard::of(s)));
}

pub(super) fn rearm(ctx: &egui::Context, s: &Session) {
    if ctx.data(|d| d.get_temp::<PenGuard>(guard_id())).is_some() {
        arm(ctx, s);
    }
}

pub(super) fn interrupted(ctx: &egui::Context, s: &Session) -> bool {
    ctx.data(|d| d.get_temp::<PenGuard>(guard_id())).is_some_and(|g| g != PenGuard::of(s))
}

pub(super) fn disarm(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<PenGuard>(guard_id()));
}

pub(super) fn current_path(ctx: &egui::Context, ectx: &EvalCtx) -> Option<ov::PathInfo> {
    let (layer, uid) = ctx.data(|d| d.get_temp::<(LayerId, u64)>(pen_id()))?;
    ov::path_of(ectx, layer, uid).filter(|p| !p.locked && p.m.inverse().is_some())
}

pub(super) struct PenScene<'a> {
    pub(super) map: ViewerMap,
    pub(super) vertex_hits: &'a [VertexHit],
    pub(super) handles: &'a [(LayerId, usize, Pos2, egui::CursorIcon)],
    pub(super) key_hits: &'a [ov::KeyHit],
    pub(super) motion_frames: &'a [ov::PathFrame],
    pub(super) paths: &'a [ov::PathInfo],
    pub(super) current: Option<ov::PathInfo>,
}

impl PenScene<'_> {
    pub(super) fn action(&self, pos: Pos2, mods: egui::Modifiers) -> PenAction {
        action(self.hit(pos), self.current.is_some(), mods.into())
    }

    fn hit(&self, pos: Pos2) -> PenHit {
        if let Some(first) = self.closes_at(pos) {
            return PenHit::CloseCurrent(first);
        }
        let reach = vertex_grab_radius(pos, self.handles.iter().map(|h| h.2));
        let vertex_at = |tangent: bool| self.editable_hits().filter(|h| h.tangent.is_some() == tangent).find(|h| h.pos.distance(pos) < reach).copied();
        if let Some(hit) = vertex_at(true) {
            return PenHit::Tangent(hit);
        }
        if let Some((hit, open_end)) = self.point_at(pos, reach) {
            return PenHit::Vertex { hit, open_end };
        }
        if self.key_hits.iter().any(|h| h.tangent.is_some() && h.pos.distance(pos) < MOTION_KEY_REACH) {
            return PenHit::MotionTangent;
        }
        if let Some(key) = ov::motion_key_at(self.key_hits, pos) {
            return PenHit::MotionKey(key);
        }
        if let Some(f) = ov::motion_frame_at(self.motion_frames, self.key_hits, pos) {
            return PenHit::MotionFrame(f);
        }
        match ov::segment_at(self.paths.iter().filter(|p| !p.locked), &self.map, pos, SEGMENT_REACH) {
            Some((layer, mask, segment, t)) => PenHit::Segment { layer, mask, segment, t },
            None => PenHit::Empty,
        }
    }

    fn closes_at(&self, pos: Pos2) -> Option<Option<VertexHit>> {
        let p = self.current.as_ref().filter(|p| p.sp.vertices.len() >= 2)?;
        let v = p.sp.vertices.first()?;
        let q = p.m.apply(gv2(v[0], v[1]));
        (self.map.to_screen([q.x, q.y]).distance(pos) < CLOSE_REACH).then(|| self.point(p.layer, p.uid, 0))
    }

    fn editable_hits(&self) -> impl Iterator<Item = &VertexHit> {
        self.vertex_hits.iter().rev().filter(|h| !self.paths.iter().any(|p| p.locked && p.layer == h.layer && p.uid == h.mask))
    }

    fn point_at(&self, pos: Pos2, reach: f32) -> Option<(VertexHit, bool)> {
        self.editable_hits()
            .filter(|h| h.tangent.is_none())
            .filter_map(|h| {
                let open_end = ov::is_open_end(self.paths, h.layer, h.mask, h.index);
                let d = h.pos.distance(pos);
                (d < if open_end { reach.max(RESUME_REACH) } else { reach }).then_some((d, *h, open_end))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, h, open_end)| (h, open_end))
    }

    fn point(&self, layer: LayerId, mask: u64, index: usize) -> Option<VertexHit> {
        self.vertex_hits.iter().find(|h| h.tangent.is_none() && h.layer == layer && h.mask == mask && h.index == index).copied()
    }
}
