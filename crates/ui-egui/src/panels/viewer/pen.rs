use super::gesture::{pen_id, vertex_grab_radius};
use super::{EvalCtx, LayerId, Pos2, VertexHit, ViewerMap, gv2, ov};
use crate::icons::Icon;

const CLOSE_REACH: f32 = 8.0;
const RESUME_REACH: f32 = 8.0;
const MOTION_KEY_REACH: f32 = 6.0;
const SEGMENT_REACH: f32 = 5.0;

#[derive(Clone, Copy)]
pub(super) enum PenHit {
    CloseCurrent,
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
        (PenHit::CloseCurrent, ..) => PenAction::Close,
        (PenHit::Vertex { hit, .. }, _, PenMod::Alt) => PenAction::ConvertVertex(hit),
        (PenHit::Vertex { hit, .. }, _, PenMod::Command) => PenAction::DeleteVertex(hit),
        (_, true, _) => PenAction::Append,
        (PenHit::Tangent(hit), false, m) => PenAction::DragTangent { hit, one_side: m == PenMod::Alt },
        (PenHit::Vertex { hit, open_end }, false, m) => PenAction::SelectMoveVertex { hit, toggle: m == PenMod::Shift, resume: open_end && m == PenMod::None },
        (PenHit::MotionTangent, false, _) => PenAction::DragMotionTangent,
        (PenHit::MotionKey(key), false, PenMod::Alt) => PenAction::ConvertMotionKey(key),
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

pub(super) fn current_path(ctx: &egui::Context, ectx: &EvalCtx) -> Option<ov::PathInfo> {
    let (layer, uid) = ctx.data(|d| d.get_temp::<(LayerId, u64)>(pen_id()))?;
    ov::path_of(ectx, layer, uid).filter(|p| p.m.inverse().is_some())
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
        if self.closes_at(pos) {
            return PenHit::CloseCurrent;
        }
        let reach = vertex_grab_radius(pos, self.handles.iter().map(|h| h.2));
        let vertex_at = |tangent: bool| self.vertex_hits.iter().rev().filter(|h| h.tangent.is_some() == tangent).find(|h| h.pos.distance(pos) < reach).copied();
        if let Some(hit) = vertex_at(true) {
            return PenHit::Tangent(hit);
        }
        if let Some(hit) = vertex_at(false) {
            let open_end = ov::open_end_at(self.paths, &self.map, pos, RESUME_REACH) == Some((hit.layer, hit.mask));
            return PenHit::Vertex { hit, open_end };
        }
        if self.key_hits.iter().any(|h| h.tangent.is_some() && h.pos.distance(pos) < MOTION_KEY_REACH) {
            return PenHit::MotionTangent;
        }
        if let Some(key) = ov::motion_key_at(self.key_hits, pos) {
            return PenHit::MotionKey(key);
        }
        if let Some((layer, mask, segment, t)) = ov::segment_at(self.paths, &self.map, pos, SEGMENT_REACH) {
            return PenHit::Segment { layer, mask, segment, t };
        }
        match ov::motion_frame_at(self.motion_frames, self.key_hits, pos) {
            Some(f) => PenHit::MotionFrame(f),
            None => PenHit::Empty,
        }
    }

    fn closes_at(&self, pos: Pos2) -> bool {
        let Some(p) = self.current.as_ref().filter(|p| p.sp.vertices.len() >= 2) else { return false };
        p.sp.vertices.first().is_some_and(|v| {
            let q = p.m.apply(gv2(v[0], v[1]));
            self.map.to_screen([q.x, q.y]).distance(pos) < CLOSE_REACH
        })
    }
}
