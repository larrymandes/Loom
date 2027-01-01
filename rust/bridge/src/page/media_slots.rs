use super::{frame::Writer, host};
use loom_motion::{Rect, Size, element_transition::{HostedSide, Moving}, modal::intersection, transforms::{Affine as Flat, Matrix}};
use loom_runtime::{controls::field_capture::{is_protected_by_its_name_alone, protected_ancestor}, display::{Affine, Effect, LoopPart, MotionLimits, Step}, layout::{page::PageLayout, style::COORDINATE, tree::Kind}, identity::InstanceId, model::{ActionId, Frame, Value}, page::{Page, Scroll, ScrollMark, Snapshot}, session::{Input, Session}, values::Values};
use loom_render::{geometry::{Affine as Shown, Edges}, page_paint::ScrollClip};
use loom_vectors::{geometry, keyframe_mask};

#[derive(Default)]
struct Ancestry {
    moves: bool,
    disabled: bool,
    restriction: Option<Value>,
    unsupported: bool,
    tracks: Vec<u32>,
    matrices: Vec<u32>,
    tilts: bool,
    turns: bool,
    window: bool,
    ancestors: Vec<u32>,
    levels: Vec<f64>,
    raised: bool,
    transitions: Vec<u32>,
    own: [f64; 2],
    opacity: f64,
    scales: bool,
    arrival: f64,
    media_scale: Option<f64>,
    path_scale: Option<f64>,
    path_opacity: Option<f64>,
    shift: [f64; 2],
    offset_shift: [f64; 2],
    offset_by_host: [f64; 2],
    leaf_offset: [f64; 2],
    scrolls: Vec<u32>,
    clips: Vec<Clip>,
    rounding: Option<(Value, f64)>,
    host: Option<Host>,
}

struct Host {
    inside: [f64; 2],
    owner: u32,
    index: u32,
}

struct Clip {
    inside: [f64; 2],
    offset_inside: [f64; 2],
    depth: u32,
    kind: u8,
    owner: u32,
    corners: Value,
    path: Value,
    radius: f64,
}

fn text<'a>(session: &'a Session<'_>, at: usize, key: u16) -> Option<&'a str> {
    session.instances().get(at)?.properties.slice(session.properties())?.iter().rev()
        .find(|p| p.key == key).and_then(|p| match p.value { Value::String(id) => session.values().string(id).ok(), _ => None })
}

pub(super) fn changed(page: &mut Page<'_>, names: &[Input<'_>]) -> Option<()> {
    let names = names.iter().map(|name| match name {
        Input::Text(value) => Some(*value),
        _ => None,
    }).collect::<Option<std::collections::HashSet<_>>>()?;
    page.invalidate_media_measurements(|session, at| text(session, at, 29).is_some_and(|name| names.contains(name)));
    Some(())
}

pub(super) fn skip(page: &Snapshot<'_, '_>, at: usize) -> bool {
    page.layout.element(at).is_some_and(|e| page.layout.is_hidden(e))
        || page.session.instances().get(at).is_some_and(|item| item.kind == Kind::Media as u8)
            && text(page.session, at, 29).is_some_and(|source| source.starts_with("layer:"))
}

pub(crate) fn lifted(page: &Snapshot<'_, '_>) -> loom_runtime::hashing::Set<u32> {
    if !page.layout.lifts_over_media || !page.session.document().has_media() { return Default::default() }
    let mut lifted = loom_render::planes::over_media(page.session, page.layout, |at| !skip(page, at as usize));
    let Some(scene) = page.display.drawing().filter(|_| !lifted.is_empty()) else { return lifted };
    let stops: Vec<_> = scene.commands.iter().enumerate().filter_map(|(at, cmd)| {
        let Step::Group { effect, end } = cmd.step else { return None };
        let is_whole = match effect {
            Effect::Mask { kind, bounds, .. } => kind.shell(bounds).is_none(),
            Effect::Clip(_) => scene.loop_at(at).is_some_and(|(track, _)| track.has(LoopPart::Mask)),
            Effect::Composite(_) => page.layout.displaces_backdrop(cmd.element),
            Effect::Shader { .. } | Effect::Replicate { .. } | Effect::AlphaFilter(_) | Effect::Mix(_) => true,
            _ => false,
        };
        let inside = scene.commands.get(at + 1..end as usize)?;
        (is_whole && inside.iter().any(|inner| inner.instance != cmd.instance)).then_some(cmd.instance)
    }).collect();
    let parent = |&at: &u32| page.session.instances().get(at as usize)?.parent;
    lifted.retain(|at| !std::iter::successors(parent(at), parent).any(|at| stops.contains(&at)));
    lifted
}

pub(super) fn is_hosted_field(page: &Snapshot<'_, '_>, at: usize) -> bool {
    page.layout.fields.hosts_text_fields && page.session.instances().get(at).is_some_and(|item| item.kind == Kind::TextField as u8)
}

pub(super) fn is_slot(page: &Snapshot<'_, '_>, at: usize) -> bool { ancestry(page, at).is_some() }

#[derive(Default)]
pub struct PlaybackPace {
    now: f64,
    turn: u64,
    budget: isize,
    held: bool,
    release: f64,
    capable: Option<bool>,
    shown: f64,
    scrolls: loom_runtime::hashing::Map<u64, ScrollPace>,
    players: loom_runtime::hashing::Map<u64, (u64, f64)>,
}

struct Paced {
    element: u32,
    rect: Edges,
    view: Edges,
    turn: Shown,
    held: bool,
    turned: bool,
    mark: usize,
}

struct ScrollPace {
    turn: u64,
    offset: [f64; 2],
    time: f64,
    velocity: Option<[f64; 2]>,
}

impl PlaybackPace {
    pub fn begin(&mut self, now: f64, page: &Snapshot<'_, '_>, desktop: bool) {
        let doc = page.session.document();
        let capable = self.capable.get_or_insert_with(|| doc.tree.properties.iter().any(|p| match (p.key, p.value) {
            (29, loom_runtime::model::PropertyValue::Constant(Value::String(id))) => desktop || doc.constants.string(id).is_some_and(|s| s.starts_with("frames:")),
            (29 | 170, _) => true,
            (125, _) => desktop,
            _ => false,
        }));
        if !*capable { return }
        self.players.retain(|_, (turn, ..)| *turn == self.turn);
        self.turn += 1;
        if now != self.now { self.budget = 4; }
        self.now = now;
        (self.held, self.release) = (false, f64::INFINITY);
        let layout = page.layout;
        for &at in layout.scroll_elements() {
            let p = layout.layout.tree.offset(at);
            let next = [p.x, p.y];
            let scroll = self.scrolls.entry(layout.identity(at).0).or_insert(ScrollPace {
                turn: self.turn, offset: next, time: now, velocity: None,
            });
            scroll.turn = self.turn;
            if scroll.offset != next {
                let dt = now - scroll.time;
                let old = scroll.velocity.unwrap_or_default();
                scroll.velocity = Some(if dt < 0.15 {
                    std::array::from_fn(|i| (old[i] + (next[i] - scroll.offset[i]) / dt.max(0.004)) / 2.)
                } else { [0.; 2] });
                (scroll.offset, scroll.time) = (next, now);
            }
        }
        self.scrolls.retain(|_, s| s.turn == self.turn);
    }

    fn velocity(&self, layout: &PageLayout, element: u32, turn: Shown) -> Option<[f64; 2]> {
        let parent = |at: &u32| Some(layout.layout.tree.n(*at).parent).filter(|&p| p != loom_runtime::layout::tree::NIL);
        let [x, y] = std::iter::successors(parent(&element), parent).filter_map(|at| {
            let scroll = self.scrolls.get(&layout.identity(at).0)?;
            scroll.velocity.filter(|_| (0. ..0.15).contains(&(self.now - scroll.time)))
        }).reduce(|[x, y], [a, b]| [x + a, y + b])?;
        Some([turn.a * x + turn.c * y, turn.b * x + turn.d * y])
    }

    pub fn held(&self) -> bool { self.held }

    pub fn release(&self) -> Option<f64> { self.held.then(|| (self.release - self.now).max(0.)) }

    pub(super) fn moved(&mut self, layout: &PageLayout) -> bool {
        if self.scrolls.is_empty() { return false }
        let shown = layout.scroll_elements().iter().map(|&at| layout.layout.tree.offset(at)).map(|p| p.x + p.y).sum();
        std::mem::replace(&mut self.shown, shown) != shown
    }

    pub fn visible_playback(&mut self, page: &Snapshot<'_, '_>, id: u64, element: u32, clip: Option<ScrollClip>, frame: Frame, source: &str) -> Option<bool> {
        self.decide(page.layout, id, &Self::paced(page, element, clip, frame), || is_still(source))
    }

    fn paced(page: &Snapshot<'_, '_>, element: u32, clip: Option<ScrollClip>, frame: Frame) -> Paced {
        let window = Edges { left: 0., top: 0., right: page.viewport.width, bottom: page.viewport.height };
        Paced {
            element, rect: Edges::frame(frame), view: clip.map_or(window, |clip| window.intersect(clip.edges)), turn: clip.map_or(Shown::IDENTITY, |clip| clip.transform), held: false, turned: false, mark: 0,
        }
    }

    fn decide(&mut self, layout: &PageLayout, id: u64, paced: &Paced, still: impl FnOnce() -> bool) -> Option<bool> {
        let Paced { rect, view, .. } = *paced;
        if !rect.intersect(view).positive() { return None }
        if self.scrolls.is_empty() { return Some(true) }
        let known = self.players.get_mut(&id);
        let since = known.as_ref().map_or(0., |(_, since)| *since);
        if let Some((turn, _)) = known && since == 0. { *turn = self.turn; return Some(true) }
        let mut start = loom_render::text::paint::Start::default();
        if let Some([x, y]) = self.velocity(layout, paced.element, paced.turn).filter(|_| !still()) {
            let fast = x.hypot(y) * 0.28 > (view.right - view.left).max(view.bottom - view.top);
            let leaves = rect.right - view.left < x * 0.25 || view.right - rect.left < -x * 0.25
                || rect.bottom - view.top < y * 0.25 || view.bottom - rect.top < -y * 0.25;
            start = loom_render::text::paint::start(false, true, fast || leaves, since, self.now, 0.08, self.budget);
            self.budget = start.budget;
            if start.held {
                let calm = self.scrolls.values().map(|scroll| scroll.time + 0.15).filter(|&calm| calm > self.now).fold(f64::INFINITY, f64::min);
                let ready = if fast || leaves { f64::INFINITY } else { start.since + 0.08 };
                self.release = self.release.min(calm.min(ready));
            }
        }
        self.held |= start.held;
        self.players.insert(id, (self.turn, if start.held { start.since } else { 0. }));
        Some(!start.held)
    }
}

fn is_still(source: &str) -> bool {
    source.starts_with("frames:") && !loom_motion::MediaSource::read(source).is_some_and(|s| s.can_advance(usize::MAX))
}

pub(super) fn visible_playback(page: &mut Page<'_>, players: &[Input<'_>], viewport: Rect, slide: Option<Scroll>, w: &mut Writer) -> Option<()> {
    let mut wanted = std::collections::HashMap::new();
    for player in players {
        let Input::List([Input::Int(key), Input::Text(name)]) = player else { return None };
        wanted.insert(*key as u64, *name);
    }
    let snapshot = page.snapshot().ok()?;
    let targets: Vec<_> = snapshot.session.instances().iter().enumerate().filter_map(|(at, item)| {
        if item.kind != Kind::Media as u8 { return None }
        Some((at as u32, item.identity.0, *wanted.get(&item.identity.0)?))
    }).collect();
    for (at, key, name) in targets {
        if !page.is_on_hidden_page(at, false) && shows_ancestor(page, at, name, viewport, slide) == Some(true) { w.u64(key)?; }
    }
    Some(())
}

fn shows_ancestor(page: &mut Page<'_>, at: u32, name: &str, mut visible: Rect, slide: Option<Scroll>) -> Option<bool> {
    let mut parent = page.snapshot().ok()?.session.instances().get(at as usize)?.parent;
    let mut found = false;
    while let Some(i) = parent {
        let snapshot = page.snapshot().ok()?;
        let layout = snapshot.layout;
        let el = layout.element(i as usize)?;
        let tree = &layout.layout.tree;
        parent = snapshot.session.instances().get(i as usize)?.parent;
        let matches = !found && layout.id(snapshot.session, el) == name;
        found |= matches;
        if !found { continue }
        if tree.style(el).has(loom_runtime::layout::style::flag::HIDDEN) { return Some(false) }
        if !matches && !matches!(tree.n(el).kind, Kind::Scroll | Kind::HScroll) { continue }
        let f = page.scroll_frame(i, slide).ok()??;
        visible = intersection(visible, Rect::new(f.x, f.y, f.width, f.height))?;
    }
    Some(found && visible.width() > 0. && visible.height() > 0.)
}

fn presenter(session: &Session<'_>, at: usize, presented: &[Input<'_>]) -> Option<(usize, u32)> {
    if presented.is_empty() { return None }
    let instances = session.instances();
    let index = |i: u32| {
        let id = instances.get(i as usize)?.identity.0;
        presented.iter().position(|key| matches!(key, Input::Int(key) if *key as u64 == id))
    };
    std::iter::successors(instances.get(at)?.parent, |&i| instances.get(i as usize)?.parent)
        .filter_map(|i| Some((i as usize, index(i)? as u32))).last()
}

fn stays(session: &Session<'_>, at: usize) -> bool {
    text(session, at, 29).is_some_and(|key| !key.is_empty() && text(session, at, 48) == Some(key))
}

fn ancestry(page: &Snapshot<'_, '_>, at: usize) -> Option<Ancestry> {
    let found = ancestry_within(page, at, false, &[])?;
    let session = page.session;
    let flies = |&i: &u32| session.instances()[i as usize].properties.slice(session.properties())
        .is_some_and(|props| props.iter().any(|p| p.key == 73 && p.value != Value::Null));
    (stays(session, at) || is_hosted_field(page, at) || !found.ancestors.iter().skip(1).any(flies)).then_some(found)
}

fn ancestry_within(page: &Snapshot<'_, '_>, at: usize, controls: bool, presented: &[Input<'_>]) -> Option<Ancestry> {
    let session = page.session;
    let instances = session.instances();
    instances.get(at)?;
    let values = session.values();
    let stays = stays(session, at);
    let mut found = Ancestry { opacity: 1., arrival: 1., ..Default::default() };
    let presenter = presenter(session, at, presented);
    let mut held = [0.; 2];
    let mut next = Some(at);
    while let Some(i) = next {
        if let Some((_, index)) = presenter.filter(|p| p.0 == i) {
            found.host = Some(Host { inside: found.shift, owner: i as u32, index });
        }
        let parent = instances.get(i)?;
        let props = parent.properties.slice(session.properties())?;
        let (mut clips, mut corners, mut path, mut radius) = (false, Value::Null, Value::Null, 0.);
        let (mut opacity, mut scale) = (1., 1.);
        let mut moves_in_host = false;
        for p in props {
            if found.host.is_some() && !matches!(p.key, 58 | 69 | 73 | 78 | 97 | 201 | 237 | 259) { continue }
            let number = || values.double(p.value);
            match p.key {
                22 => opacity = number()?,
                51 if matches!(p.value, Value::String(id) if values.string(id).is_ok_and(|s| s.contains('|'))) => {
                    moves_in_host = i == at;
                    if found.transitions.last() != Some(&(i as u32)) { found.transitions.push(i as u32); }
                }
                19 => radius = number().unwrap_or(0.),
                109 => corners = p.value,
                42 => clips = values.truth(p.value).ok()?,
                201 => found.raised |= values.truth(p.value).unwrap_or(true),
                69 => if let Value::String(id) = p.value {
                    match values.string(id).ok()? {
                        "none" => found.restriction = Some(p.value),
                        "sensitive" if found.restriction.is_none() => found.restriction = Some(p.value),
                        _ => {}
                    }
                },
                58 if i == at => (),
                58 | 259 => found.disabled |= values.truth(p.value).unwrap_or(true),
                97 | 237 if values.truth(p.value).unwrap_or(true) => return None,
                79 => {
                    path = values.lookup(p.value, "path").unwrap_or(Value::Null);
                    let is_drawn = |field| values.lookup(p.value, field).is_ok_and(|v| v != Value::Null);
                    if path != Value::Null && ["stroke", "outline"].into_iter().any(is_drawn) { return None }
                }
                78 if p.value != Value::Null => return None,
                46 => match number() {
                    Some(value) if value.is_finite() && value >= 0. => scale = value.min(COORDINATE),
                    _ => found.unsupported = true,
                },
                146 | 147 if controls && i == at && parent.kind == Kind::Media as u8 && number() == Some(-1.) => {}
                146 | 147 | 47 => match number() {
                    Some(value) if value.is_finite() => {
                        found.turns |= value != if p.key == 47 { 0. } else { 1. };
                    }
                    _ => found.unsupported = true,
                },
                77 => found.unsupported |= number() != Some(0.),
                host::KEYFRAMES_KEY => match p.value {
                    Value::Null => {}
                    Value::Record(id) => {
                        let (keys, samples) = values.record(id).ok()?;
                        for (&key, &sample) in keys.iter().zip(samples) {
                            match sample {
                                Value::List(range) if range.count != 0 => {
                                    match values.string(key).ok()? {
                                        "times" | "curve" | "curves" => continue,
                                        "opacity" | "x" | "y" | "scale" | "scaleX" | "scaleY" | "rotation" => {}
                                        "matrix" => found.tilts = true,
                                        "maskRect" if i == at => (found.window, found.tilts) = (true, true),
                                        _ => found.unsupported = true,
                                    }
                                    found.moves = true;
                                    if found.tracks.last() != Some(&(i as u32)) { found.tracks.push(i as u32); }
                                }
                                Value::Record(_) | Value::Spans(_) => found.unsupported = true,
                                _ => {}
                            }
                        }
                    }
                    _ => found.unsupported = true,
                },
                84 if p.value != Value::Null => found.matrices.push(i as u32),
                250 if p.value != Value::Null => found.tilts = true,
                81 | 116 if !stays && i != at => found.unsupported |= p.value != Value::Null && number() != Some(1.),
                _ => {}
            }
        }
        if found.host.is_some() {
            next = parent.parent.map(|n| n as usize);
            continue;
        }
        found.ancestors.push(i as u32);
        if scale != 1. { *found.media_scale.get_or_insert(1.) *= scale; }
        if i != at && let Some(pose) = page.display.drawing().and_then(|scene| scene.arriving_pose(parent.identity)) {
            found.shift[0] += pose.offset[0];
            found.shift[1] += pose.offset[1];
            found.arrival *= pose.opacity;
        }
        let scroll = Kind::from_code(parent.kind).filter(|kind| matches!(kind, Kind::Scroll | Kind::HScroll));
        if scroll.is_some() { held = [0.; 2]; }
        let inside = [found.shift[0] - held[0], found.shift[1] - held[1]];
        let (offset_inside, mut shown) = (found.offset_shift, opacity);
        if let Some(e) = page.layout.element(i) {
            shown = page.layout.moving_opacity(e).unwrap_or(opacity);
            if let Some((scale, fade)) = page.layout.mounted_scroll_path(e) {
                *found.path_scale.get_or_insert(1.) *= scale;
                if let Some(level) = fade {
                    *found.path_opacity.get_or_insert(1.) *= level;
                    shown = level;
                    if i == at { opacity = level; }
                }
            }
            found.scales |= page.layout.is_scaling(e);
            let mut moved = if found.tracks.last() == Some(&(i as u32)) { [0.; 2] } else { page.layout.moving_offset_delta(e) };
            if moves_in_host { found.offset_by_host = std::mem::take(&mut moved); }
            if i == at { found.leaf_offset = moved; }
            found.offset_shift = [found.offset_shift[0] + moved[0], found.offset_shift[1] + moved[1]];
            let flown = if (controls || i != at) && !moves_in_host { page.layout.matched_offset_delta(e) } else { [0.; 2] };
            let swiped = [page.layout.row_offset(e), 0.];
            let dragged = page.layout.dragged_offset(e);
            let dragged = [dragged.x, dragged.y];
            if page.layout.is_held_row(e) { held = dragged; }
            for [dx, dy] in [moved, flown, swiped, dragged] {
                found.shift[0] += dx;
                found.shift[1] += dy;
            }
        }
        found.levels.push(shown);
        if i == at { (found.own, found.rounding) = ([opacity, shown], Some((corners, radius))); } else { found.opacity *= shown; }
        if clips && i != at { found.clips.push(Clip { inside, offset_inside, depth: found.scrolls.len() as u32, kind: 0, owner: i as u32, corners, path, radius }) }
        if let Some(scroll) = scroll {
            found.scrolls.push(i as u32);
            found.clips.push(Clip { inside, offset_inside, depth: found.scrolls.len() as u32, kind: 1 + u8::from(scroll == Kind::Scroll), owner: i as u32, corners: Value::Null, path: Value::Null, radius: 0. });
        }
        next = parent.parent.map(|n| n as usize);
    }
    Some(found)
}

fn motion(page: &mut Page<'_>, found: &Ancestry, from: usize, inside: [f64; 2]) -> Option<Affine> {
    let [mut rest, mut shown] = [Affine::scaled(1., 1.); 2];
    for (i, &at) in found.ancestors.iter().enumerate().skip(from) {
        let turns = |layout: &PageLayout, frame| {
            let element = layout.element(at as usize)?;
            if layout.layout.tree.n(element).kind.transparent() { return Some((None, None)) }
            Some((layout.turn_of(element, frame), layout.moving_transform(element, frame)))
        };
        if turns(page.snapshot().ok()?.layout, Frame::default())? == (None, None) { continue }
        let frame = page.resting_unposed_frame(at).ok()?;
        let (still, current) = turns(page.snapshot().ok()?.layout, frame)?;
        let still = still.unwrap_or(Affine::scaled(1., 1.));
        let [x, y] = if i == 0 { found.offset_by_host } else { [0.; 2] };
        rest = rest.then(still).then(Affine::moved(x, y));
        shown = shown.then(current.unwrap_or(still));
    }
    rest = rest.then(Affine::moved(found.offset_shift[0] - inside[0], found.offset_shift[1] - inside[1]));
    Some(rest.inverse().map_or(Affine::scaled(0., 0.), |back| back.then(shown)))
}

fn scaling(page: &mut Page<'_>, found: &Ancestry, from: usize) -> Option<Affine> {
    let mut shown = Affine::scaled(1., 1.);
    for &at in &found.ancestors[from..] {
        let frame = page.resting_unposed_frame(at).ok()?;
        let layout = page.snapshot().ok()?.layout;
        let element = layout.element(at as usize)?;
        if layout.layout.tree.n(element).kind.transparent() { continue }
        if let Some(turn) = layout.moving_transform(element, frame).or_else(|| layout.turn_of(element, frame)) { shown = shown.then(turn); }
    }
    Some(shown).filter(|shown| (shown.b, shown.c) == (0., 0.) && (shown.a - shown.d).abs() < 1e-9 && shown.a >= 0.)
}

fn drawable(pose: Matrix, [x, y]: [f64; 2]) -> Matrix {
    let [a, b, _, _, c, d, ..] = pose.0;
    let is_drawn = (a * d - b * c).is_finite() && pose.0.iter().all(|v| v.is_finite());
    if is_drawn { pose } else { Matrix::affine(Flat([0., 0., 0., 0., x, y])) }
}

fn flat(pose: Matrix) -> Option<Affine> {
    let [a, b, _, f, c, d, _, g, .., tx, ty, _, w] = pose.0;
    ([b, c, f, g, w] == [0., 0., 0., 0., 1.]).then_some(Affine { a, b, c, d, tx, ty })
}

fn pin(session: &Session<'_>, at: usize) -> u64 {
    let instances = session.instances();
    let mut next = Some(at);
    while let Some(instance) = next.and_then(|i| instances.get(i)) {
        let held = instance.properties.slice(session.properties()).and_then(|props| props.iter().rev().find(|p| p.key == 292 && p.action.is_none()));
        if held.is_some_and(|p| p.value != Value::Null) { return instance.identity.0 }
        next = instance.parent.map(|n| n as usize);
    }
    0
}

pub(super) fn requested(kinds: &[Input<'_>]) -> Option<[bool; 256]> {
    let mut wanted = [false; 256];
    for kind in kinds {
        let Input::Int(code) = kind else { return None };
        *wanted.get_mut(usize::try_from(*code).ok()?)? = true;
    }
    Some(wanted)
}

fn ordered(page: &mut Page<'_>, kinds: &[Input<'_>], controls: bool, shields: bool) -> Option<Vec<u32>> {
    #[cfg(test)]
    ORDERS.set(ORDERS.get() + 1);
    let mut wanted = requested(kinds)?;
    if !controls { wanted[Kind::TextField as usize] = true; }
    let snapshot = page.snapshot().ok()?;
    let mounts = |at: u32| controls || is_hosted_field(&snapshot, at as usize);
    let mut order: Vec<u32> = snapshot.session.instances().iter().enumerate()
        .filter(|(_, item)| wanted[item.kind as usize]).map(|(at, _)| at as u32).take(2).collect();
    if order.len() > 1 {
        order.clear();
        snapshot.layout.visit_paint_order(|kind, at| {
            if wanted[kind as usize] { order.push(at) }
        });
        order.sort_by_key(|&at| snapshot.layout.element(at as usize).is_some_and(|e| snapshot.layout.lifted_offset(e).is_some()));
    }
    order.retain(|&at| shields && snapshot.session.instances()[at as usize].kind == Kind::Media as u8
        || !controls && is_hosted_field(&snapshot, at as usize) && is_protected_by_its_name_alone(snapshot.session, at as usize)
        || !protected_ancestor(snapshot.session, at as usize));
    order.retain(|&at| if mounts(at) {
        snapshot.layout.element(at as usize).is_some_and(|e| !snapshot.layout.is_hidden(e))
            && ancestry_within(&snapshot, at as usize, controls, &[]).is_some()
    } else { !skip(&snapshot, at as usize) && ancestry_within(&snapshot, at as usize, false, &[]).is_some() });
    order.retain(|&at| {
        let keep = controls && page.snapshot().is_ok_and(|s| s.session.instances()[at as usize].kind == Kind::Media as u8);
        !page.is_on_hidden_page(at, keep)
    });
    Some(order)
}

type Key = (Vec<u64>, Vec<Option<loom_runtime::display::Loop>>);

fn moving(page: &Snapshot<'_, '_>, now: f64) -> Option<Vec<(u32, Key)>> {
    let run = |i: usize| page.layout.slot_track(page.layout.element(i)?, now);
    let parent = |&i: &usize| page.session.instances()[i].parent.map(|n| n as usize);
    let mut found: Vec<_> = page.display.drawing()?.commands.iter()
        .filter(|cmd| matches!(cmd.step, Step::Control { kind: Kind::Media, .. })).map(|cmd| cmd.instance)
        .filter(|&at| std::iter::successors(Some(at as usize), parent).any(|i| run(i).is_some()))
        .filter_map(|at| {
            let found = ancestry(page, at as usize).filter(|_| !skip(page, at as usize))?;
            let mut key = vec![[found.unsupported, found.tilts, found.turns, found.moves, found.window, found.path_scale.is_some()].into_iter().fold(0, |bits, on| bits << 1 | u64::from(on))];
            let fades = found.ancestors.iter().filter_map(|&index| run(index as usize)).any(|run| run.has(LoopPart::Fade));
            let leans = found.tilts || !found.matrices.is_empty();
            let (mut runs, mut still, mut place, mut kept) = (Vec::new(), Vec::new(), [0.; 2], 1);
            for (i, (&index, &level)) in found.ancestors.iter().zip(&found.levels).enumerate() {
                let e = page.layout.element(index as usize)?;
                let run = run(index as usize);
                let level = if fades { level } else { 1. };
                let frame = page.layout.insets(e).placed(page.layout.layout.tree.n(e).frame);
                let own = Frame { x: 0., y: 0., ..frame };
                let pose = page.layout.mounted_pose(e, own, false, run.is_none(), None)?.0.unwrap_or(Matrix::IDENTITY);
                let seen = page.layout.layout.tree.offset(e);
                place = [place[0] - seen.x, place[1] - seen.y];
                key.extend(place.into_iter().chain([own.width, own.height]).chain(page.layout.pivot(e, own))
                    .chain(run.and_then(|run| run.slot_span()).into_iter().flatten()).map(f64::to_bits));
                if pose != Matrix::IDENTITY || level != 1. { still.extend([i as f64, level].into_iter().chain(pose.0).map(f64::to_bits)); }
                let run = run.or_else(|| page.layout.handed_track(e));
                if run.is_some() || leans && pose != Matrix::IDENTITY { kept = key.len(); }
                runs.push(run.cloned());
                place = [frame.x, frame.y];
            }
            key.truncate(kept);
            key.extend(still);
            Some((at, (key, runs)))
        }).collect();
    found.sort_unstable_by_key(|item: &(u32, Key)| item.0);
    found.dedup_by_key(|item| item.0);
    Some(found)
}

#[derive(Default)]
pub(super) struct Changes {
    pub(super) playback: PlaybackPace,
    cursor: u64,
    records: std::collections::HashMap<u64, Vec<u8>>,
    reads: Reads,
    scratch: Vec<u8>,
    keys: std::collections::HashMap<u64, Key>,
    mark: Option<ScrollMark>,
    asked: (Vec<i64>, std::collections::HashSet<u64>, [bool; 3]),
    order: Vec<(u32, Spot)>,
}

enum Spot {
    Still,
    Rides(Vec<usize>, Option<Paced>),
    Changes,
}

struct Placed {
    frame: Option<std::ops::Range<usize>>,
    spot: Spot,
}

#[derive(Default)]
pub(super) struct HostedViews {
    seen: u64,
    most: usize,
    entering: std::collections::HashMap<u64, Moving>,
    of: std::collections::HashMap<u64, HostedView>,
}

struct HostedView {
    since: f64,
    asked: bool,
    gone: f64,
    frame: Frame,
    ways: Vec<Way>,
    above: Vec<u64>,
}

struct Way {
    owner: u64,
    exit: Option<HostedSide>,
    frame: Frame,
    pivot: [f64; 2],
    index: u32,
}

impl HostedViews {
    fn entered(&self, way: &Way) -> Moving {
        self.entering.get(&way.owner).cloned().unwrap_or_default()
    }

    fn enter(&self, view: &HostedView, now: f64) -> Vec<Handed> {
        let ways: Vec<_> = view.ways.iter().map(|way| (way, self.entered(way))).collect();
        let end = ways.iter().map(|(_, moving)| moving.end()).fold(now, f64::max);
        view.tracks(now, end, ways)
    }

    pub(super) fn leave(&mut self, id: u64, entered: bool, now: f64, page: &Snapshot<'_, '_>) -> Vec<Handed> {
        let Some(known) = self.of.get_mut(&id) else { return Vec::new() };
        known.asked |= known.exits();
        let view = HostedView { ways: std::mem::take(&mut known.ways), above: std::mem::take(&mut known.above), ..*known };
        let nearest = view.above.iter().find_map(|&id| page.layout.mounted_instance(InstanceId(id)));
        if nearest.is_some_and(|at| protected_ancestor(page.session, at as usize)) { return Vec::new() }
        let drawn = page.display.drawing().map(|scene| &scene.exits);
        let before = |way: &Way| if entered { self.entered(way) } else { Moving::default() };
        let (mut ways, mut end) = (Vec::new(), now);
        for way in &view.ways {
            let Some(exit) = way.exit.filter(|_| page.layout.mounted_instance(InstanceId(way.owner)).is_none()) else {
                ways.push((way, before(way)));
                continue;
            };
            let moving = match drawn.filter(|_| entered || way.owner != id).and_then(|exits| exits.leaving(way.owner)) {
                Some(moving) => moving.clone(),
                None => {
                    let (mut entered, mut moving) = (before(way), Moving::hosted(&exit, Size { width: way.frame.width, height: way.frame.height }, now, false));
                    moving.fade_on(&mut entered, now);
                    ways.push((way, entered));
                    moving
                }
            };
            end = end.max(moving.end());
            ways.push((way, moving));
        }
        view.tracks(now, end, ways)
    }

    pub(super) fn exits(&self, id: u64) -> bool {
        self.of.get(&id).is_some_and(HostedView::exits)
    }

    #[cfg(test)]
    pub(super) fn places(&self) -> std::collections::HashMap<u64, Vec<f64>> {
        let sides = |f: &Frame| [f.x, f.y, f.width, f.height].map(|side| (side * 1e6).round());
        self.of.iter().map(|(id, view)| (*id, sides(&view.frame).into_iter().chain(view.ways.iter().flat_map(|way| sides(&way.frame).into_iter().chain(way.pivot))).collect())).collect()
    }

    fn ride(&mut self, id: u64, distance: f64, rides: impl Fn(u32) -> bool) {
        let Some(view) = self.of.get_mut(&id) else { return };
        view.frame.y -= distance;
        for way in view.ways.iter_mut().filter(|way| rides(way.index)) {
            way.frame.y -= distance;
            way.pivot[1] -= distance;
        }
    }

    fn keep(&mut self, id: u64, view: HostedView, layout: &PageLayout, now: f64) {
        self.of.insert(id, view);
        if self.of.len().max(self.entering.len()) <= self.most { return }
        self.of.retain(|&id, view| {
            if layout.mounted_instance(InstanceId(id)).is_some() { return true }
            let can_be_asked = view.gone >= now;
            view.gone = view.gone.min(now);
            can_be_asked
        });
        self.entering.retain(|&owner, moving| moving.moves(now) || layout.mounted_instance(InstanceId(owner)).is_some());
        self.most = self.of.len().max(self.entering.len()) * 3 / 2 + 16;
    }
}

impl HostedView {
    fn exits(&self) -> bool {
        self.asked || self.ways.iter().any(|way| way.exit.is_some())
    }

    fn tracks(&self, now: f64, end: f64, ways: Vec<(&Way, Moving)>) -> Vec<Handed> {
        let duration = end - now;
        if !duration.is_finite() || duration <= 0. { return Vec::new() }
        let pieces = (duration * SAMPLES_A_SECOND).ceil().clamp(1., MOST_SAMPLES);
        let keys: Vec<_> = ways.iter().flat_map(|(_, moving)| moving.ends()).map(|end| (end - now) / duration).filter(|key| (0. ..=1.).contains(key)).collect();
        let mut times: Vec<_> = keys.iter().copied().chain(grid(pieces)).collect();
        times.sort_by(f64::total_cmp);
        times.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
        let center = [self.frame.x + self.frame.width * 0.5, self.frame.y + self.frame.height * 0.5];
        let [mut poses, mut fades] = [6, 9].map(|kind| Handed { kind, span: [now, duration, 0., 1., -1.], rows: Vec::with_capacity(times.len()) });
        for time in times {
            let (mut scale, mut place, mut opacity) = (1., center, 1.);
            for (way, moving) in &ways {
                let pose = moving.pose(if time < 1. { now + time * duration } else { end + 0.001 });
                scale *= pose.scale;
                opacity *= pose.opacity;
                for (i, by) in [pose.offset.x, pose.offset.y].into_iter().enumerate() {
                    place[i] = way.pivot[i] + (place[i] - way.pivot[i]) * pose.scale + by;
                }
            }
            poses.rows.push((time, drawable(Matrix::affine(Flat([scale, 0., 0., scale, place[0] - center[0], place[1] - center[1]])), [0.; 2]).0.to_vec()));
            fades.rows.push((time, vec![opacity]));
        }
        thin(&mut poses.rows, 0.0625, &keys, corners([0.; 2], &self.frame));
        thin(&mut fades.rows, 0.001, &keys, |level| [level[0]]);
        [(poses, &Matrix::IDENTITY.0[..]), (fades, &[1.][..])].into_iter()
            .filter(|(track, still)| track.rows.iter().any(|row| row.1 != *still)).map(|(track, _)| track).collect()
    }
}

type Reads = std::collections::HashMap<(ActionId, usize), bool>;

#[cfg(test)]
thread_local! { pub(super) static RECORDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; pub(super) static ORDERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

impl Changes {
    #[cfg(test)]
    pub(super) fn all(&self) -> Vec<(u64, Vec<u8>)> { self.records.iter().map(|(id, record)| (*id, record.clone())).collect() }

    pub(super) fn write(&mut self, page: &mut Page<'_>, now: f64, kinds: &[Input<'_>], since: u64, controls: bool, presented: &[Input<'_>], shields: bool, still: &[Input<'_>], drawn_faces: bool, mode: &str, mut hosted_views: Option<(&mut HostedViews, u64)>, w: &mut Writer) -> Option<()> {
        let moves = mode == "mediaUpdates";
        let apart = mode == "movingMedia";
        let still: std::collections::HashSet<_> = still.iter().filter_map(|id| if let Input::Int(id) = id { Some(*id as u64) } else { None }).collect();
        let reset = since != self.cursor;
        let follows = !controls && !apart && !shields && presented.is_empty();
        let asked = (kinds.iter().filter_map(|kind| if let Input::Int(kind) = kind { Some(*kind) } else { None }).collect(), still, [controls, shields, drawn_faces]);
        let distance = self.mark.as_ref().filter(|_| !reset && !apart && self.asked == asked).and_then(|mark| page.snapshot().ok()?.scrolled_since(mark));
        self.asked = asked;
        let mut spots = std::mem::take(&mut self.order);
        let order = if distance.is_some() { spots.iter().map(|(at, _)| (*at, Key::default())).collect() }
            else if apart { moving(&page.snapshot().ok()?, now)? }
            else { ordered(page, kinds, controls, shields)?.into_iter().map(|at| (at, Key::default())).collect() };
        if distance.is_none() { spots.clear(); }
        let snapshot = page.snapshot().ok()?;
        self.mark = if apart { None } else { snapshot.scroll_mark() };
        let scroll = self.mark.as_ref().filter(|_| follows).map(|mark| mark.scroll);
        let instances = snapshot.session.instances();
        let mut live = std::collections::HashSet::with_capacity(order.len());
        let mut ids = Vec::with_capacity(order.len());
        for (rank, &(at, _)) in order.iter().enumerate() {
            let id = instances.get(at as usize)?.identity.0;
            if !live.insert(id) { return None }
            ids.push(id);
            if follows && let Some(distance) = distance && let Some((_, Spot::Rides(_, Some(paced)))) = spots.get_mut(rank) {
                paced.rect.top -= distance;
                paced.rect.bottom -= distance;
                let held = self.playback.decide(snapshot.layout, id, paced, || false).map_or(paced.held, |plays| !plays);
                (paced.turned, paced.held) = (held != paced.held, held);
            }
        }
        let mut removed = 0;
        w.put(&[0; 16])?;
        if !reset {
            for key in self.records.keys().filter(|key| !live.contains(key)) {
                w.u64(*key)?;
                removed += 1u32;
            }
        }
        let mut scratch = Writer(std::mem::take(&mut self.scratch));
        let (mut updated, mut keys) = (Vec::new(), Vec::new());
        let (mut total, mut ridden) = (0usize, 0u32);
        for ((rank, (at, key)), id) in order.into_iter().enumerate().zip(ids) {
            if apart && !reset && self.keys.get(&id) == Some(&key) { continue }
            if follows && let Some(distance) = distance && let Some((_, spot)) = spots.get_mut(rank).filter(|(_, spot)| !matches!(spot, Spot::Changes)) {
                if let Spot::Rides(sides, paced) = &*spot && let turned = paced.as_ref().filter(|paced| paced.turned) && (turned.is_some() || distance != 0.) {
                    let record = self.records.get_mut(&id)?;
                    for &at in sides {
                        let side: &mut [u8; 8] = record.get_mut(at..at + 8)?.try_into().ok()?;
                        *side = (f64::from_le_bytes(*side) - distance).to_le_bytes();
                    }
                    if let Some(paced) = turned {
                        *record.get_mut(paced.mark)? = 1 + u8::from(paced.held);
                        w.count(record.len())?;
                        w.put(record)?;
                    } else { ride(record, sides, w)?; }
                    ridden += 1;
                    if distance != 0. && let Some((views, _)) = &mut hosted_views {
                        let layout = page.snapshot().ok()?.layout;
                        views.ride(id, distance, |index| layout.element(index as usize).zip(scroll).is_some_and(|(e, scroll)| layout.is_inside(e, scroll)));
                    }
                }
                continue;
            }
            #[cfg(test)]
            RECORDS.set(RECORDS.get() + 1);
            scratch.0.clear();
            scratch.count(rank)?;
            let Placed { frame, spot } = record(page, now, at, controls, apart, drawn_faces, self.asked.1.contains(&id), scroll, hosted_views.as_mut().map(|(all, source)| (&mut **all, *source, !self.records.contains_key(&id))), presented, &mut self.reads, Some(&mut self.playback), &mut scratch)?;
            let rode = self.records.get_mut(&id).filter(|_| !reset).and_then(|before| rode(before, &scratch.0, &spot, w));
            ridden += u32::from(rode.is_some());
            let spot = if follows { spot } else { Spot::Changes };
            if distance.is_some() { spots[rank] = (at, spot); } else if !apart { spots.push((at, spot)); }
            if rode.is_some() { continue }
            if apart { keys.push((id, key)); }
            total = total.checked_add(scratch.0.len())?;
            if total > 32 << 20 { return None }
            let previous = if reset { None } else { self.records.get(&id) };
            if previous == Some(&scratch.0) { continue }
            if moves && let Some(frame) = frame && let Some(old) = previous
                && old.len() == scratch.0.len()
                && old[..frame.start] == scratch.0[..frame.start]
                && old[frame.end..] == scratch.0[frame.end..] {
                w.count(13 + frame.len())?;
                w.u32(u32::MAX)?;
                w.byte(Kind::Media as u8)?;
                w.u64(id)?;
                let start = w.0.len();
                w.put(&scratch.0[frame.clone()])?;
                updated.push((id, start..w.0.len(), Some(frame)));
            } else {
                w.count(scratch.0.len())?;
                let start = w.0.len();
                w.put(&scratch.0)?;
                updated.push((id, start..w.0.len(), None));
            }
        }
        self.scratch = scratch.0;
        self.order = spots;
        if let Some((hosted_views, _)) = hosted_views { hosted_views.seen = page.snapshot().ok()?.session.next_identity(); }
        self.keys.extend(keys);
        self.keys.retain(|id, _| live.contains(id));
        let count = ridden + u32::try_from(updated.len()).ok()?;
        if reset || count + removed > 0 || self.cursor == 0 {
            self.cursor = self.cursor.checked_add(1)?;
            self.records.retain(|k, _| live.contains(k));
            for (id, range, frame) in updated {
                let data = self.records.entry(id).or_default();
                if let Some(frame) = frame {
                    data.get_mut(frame)?.copy_from_slice(&w.0[range]);
                } else {
                    data.clear();
                    data.extend_from_slice(&w.0[range]);
                }
            }
        }
        w.0[..8].copy_from_slice(&self.cursor.to_le_bytes());
        w.0[8..12].copy_from_slice(&count.to_le_bytes());
        w.0[12..16].copy_from_slice(&if reset { u32::MAX } else { removed }.to_le_bytes());
        Some(())
    }
}

fn side(record: &[u8], at: usize) -> Option<f64> { Some(f64::from_le_bytes(record.get(at..at + 8)?.try_into().ok()?)) }

fn ride(record: &[u8], sides: &[usize], w: &mut Writer) -> Option<()> {
    w.count(53)?;
    w.u32(u32::MAX)?;
    w.put(record.get(4..13)?)?;
    w.put(record.get(sides[0] - 8..sides[0] + 24)?)?;
    w.put(record.get(..4)?)?;
    w.count(sides.len() - 1)
}

fn rode(before: &mut [u8], now: &[u8], spot: &Spot, w: &mut Writer) -> Option<()> {
    let Spot::Rides(sides, _) = spot else { return None };
    if before.len() != now.len() || before == now { return None }
    let distance = side(now, sides[0])? - side(before, sides[0])?;
    let mut from = 4;
    for &at in sides {
        if before[from..at] != now[from..at] || (side(now, at)? - side(before, at)? - distance).abs() > 1e-6 { return None }
        from = at + 8;
    }
    if before[from..] != now[from..] { return None }
    before.copy_from_slice(now);
    ride(now, sides, w)
}

pub(super) fn write(page: &mut Page<'_>, now: f64, kinds: &[Input<'_>], w: &mut Writer) -> Option<()> {
    let order = ordered(page, kinds, false, false)?;
    w.count(order.len())?;
    let mut reads = Reads::new();
    for at in order { record(page, now, at, false, false, false, false, None, None, &[], &mut reads, None, w)?; }
    Some(())
}

fn within(rect: Frame, bounds: Frame) -> Frame { Frame { x: bounds.x + rect.x, y: bounds.y + rect.y, ..rect } }

fn window_points(window: Frame, bounds: Frame, own: Matrix) -> ([[f64; 2]; keyframe_mask::MAX_POLYGON], usize) {
    let [m11, m12, _, m14, m21, m22, _, m24, _, _, _, _, m41, m42, _, m44] = own.0;
    let rect = |r: Frame| geometry::Rect { x: r.x, y: r.y, width: r.width, height: r.height };
    let own = keyframe_mask::Planar { m11, m12, m14, m21, m22, m24, m41, m42, m44 };
    own.polygon_points(&rect(Frame { x: window.x - bounds.x, y: window.y - bounds.y, ..window }), &rect(bounds), [0.; 2])
}

fn pulled_back(window: Frame, bounds: Frame, own: Matrix) -> (Frame, String) {
    use std::fmt::Write;
    let (points, count) = window_points(window, bounds, own);
    let points = &points[..count];
    let [low, high] = [f64::min as fn(f64, f64) -> f64, f64::max].map(|pick| {
        points.iter().copied().reduce(|a, b| [pick(a[0], b[0]), pick(a[1], b[1])]).unwrap_or([bounds.x, bounds.y])
    });
    let mut path = String::new();
    for (i, [x, y]) in points.iter().enumerate() {
        let _ = write!(path, "{}{} {} ", if i == 0 { 'M' } else { 'L' }, x - low[0], y - low[1]);
    }
    if count > 0 { path.push('Z'); }
    (Frame { x: low[0], y: low[1], width: high[0] - low[0], height: high[1] - low[1] }, path)
}

struct Link {
    element: u32,
    bounds: Frame,
    level: f64,
    still: Option<Matrix>,
    required: bool,
    keyed: bool,
}

pub(super) struct Handed {
    kind: u8,
    span: [f64; 5],
    rows: Vec<(f64, Vec<f64>)>,
}

impl Handed {
    pub(super) fn write(&self, w: &mut Writer) -> Option<()> {
        w.byte(self.kind)?;
        w.floats(&self.span)?;
        w.count(self.rows.len())?;
        w.count(self.rows.first()?.1.len())?;
        for (time, values) in &self.rows { w.floats(&[*time])?; w.floats(values)?; }
        Some(())
    }
}

fn corners([x, y]: [f64; 2], frame: &Frame) -> impl Fn(&[f64]) -> [f64; 8] {
    let (w, h) = (frame.width * 0.5, frame.height * 0.5);
    move |m| {
        let at = |x: f64, y: f64| [x * m[0] + y * m[4] + m[12], x * m[1] + y * m[5] + m[13]];
        let [[a, b], [c, d], [e, f]] = [at(x - w, y - h), at(x + w, y - h), at(x - w, y + h)];
        [a, b, c, d, e, f, c + e - a, d + f - b]
    }
}

fn thin<const N: usize>(rows: &mut Vec<(f64, Vec<f64>)>, limit: f64, keys: &[f64], seen: impl Fn(&[f64]) -> [f64; N]) {
    let Some(first) = rows.first() else { return };
    let mut from = (first.0, seen(&first.1));
    let (mut last, mut range, mut kept) = (from, [[f64::NEG_INFINITY, f64::INFINITY]; N], vec![true; rows.len()]);
    for (i, row) in rows.iter().enumerate().skip(1) {
        let point = (row.0, seen(&row.1));
        let slope = |from: (f64, [f64; N]), k: usize, by: f64| (point.1[k] - from.1[k] + by) / (point.0 - from.0);
        let fits = (0..N).all(|k| (range[k][0]..=range[k][1]).contains(&slope(from, k, 0.)));
        let turns = !fits || keys.iter().any(|key| (key - last.0).abs() < 1e-9);
        kept[i - 1] = i == 1 || turns;
        if turns { (from, range) = (last, [[f64::NEG_INFINITY, f64::INFINITY]; N]); }
        for k in 0..N { range[k] = [range[k][0].max(slope(from, k, -limit)), range[k][1].min(slope(from, k, limit))]; }
        last = point;
    }
    let mut kept = kept.into_iter();
    rows.retain(|_| kept.next() == Some(true));
}

const SAMPLES_A_SECOND: f64 = 120.;
const MOST_SAMPLES: f64 = 2048.;

fn grid(pieces: f64) -> impl Iterator<Item = f64> {
    (0..=pieces as usize).map(move |i| i as f64 / pieces).chain((pieces > 1.).then_some(0.5 / pieces))
}

#[cfg(test)]
thread_local! { static HANDED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

fn handed(layout: &PageLayout, chain: &[Link], has_window: bool, frame: &Frame, ordinary: bool, apart: bool, now: f64) -> Option<Vec<Handed>> {
    #[cfg(test)]
    HANDED.set(HANDED.get() + 1);
    let own_window = |i: usize| has_window && i == 0;
    let loops: Vec<_> = chain.iter().enumerate().map(|(i, link)| {
        if ordinary {
            return layout.slot_track(link.element, now)
                .filter(|track| i == 0 || track.span().is_some_and(|span| span[3] <= 1.))
        }
        layout.handed_track(link.element).filter(|track| track.has(LoopPart::Matrix) || own_window(i))
    }).collect();
    let spans = loops.iter().flatten().map(|track| track.slot_span()).collect::<Option<Vec<_>>>()?;
    let Some(&first) = spans.first() else { return Some(Vec::new()) };
    let ends = |s: &[f64; 4]| s[0] + s[1] * s[3] * (1. + s[2]);
    let shared = spans.iter().all(|span| *span == first);
    let span = if shared { first } else {
        let start = spans.iter().fold(f64::INFINITY, |a, s| a.min(s[0]));
        let last = spans.iter().map(ends).fold(start, f64::max);
        let next = spans.iter().map(ends).fold(f64::INFINITY, f64::min) + 1.;
        [start, if apart { last.min(next) } else { last } - start, 0., 1.]
    };
    if !span[1].is_finite() || span[1] <= 0. { return None }
    let turns = loops.iter().flatten().any(|track| track.has(LoopPart::Matrix) || ordinary && track.has(LoopPart::Turn));
    let fades_active = ordinary && loops.iter().flatten().any(|track| track.has(LoopPart::Fade));
    let linear_fade = fades_active && shared && !turns && loops.iter().flatten().count() == 1
        && loops.iter().flatten().all(|track| track.rows(LoopPart::Fade).iter().skip(1)
            .all(|row| row[3] == row[4] && row[5] == row[6]));
    let pieces = if linear_fade { 1. } else { (span[1] * SAMPLES_A_SECOND).ceil().clamp(1., MOST_SAMPLES) };
    let keys: Vec<f64> = loops.iter().flatten().filter(|_| ordinary && shared).flat_map(|track| track.slot_times()).collect();
    let mut times: Vec<f64> = keys.iter().copied().chain(grid(pieces)).collect();
    for (track, own) in loops.iter().flatten().zip(&spans) {
        if shared { times.extend(track.placing_times()); continue }
        for cycle in 0..(own[3] * (1. + own[2])).ceil().min(MOST_SAMPLES) as usize {
            let back = own[2] != 0. && cycle % 2 == 1;
            times.extend(track.placing_times().map(|key| {
                (own[0] - span[0] + (cycle as f64 + if back { 1. - key } else { key }) * own[1]) / span[1]
            }));
        }
    }
    times.retain(|time| (0. ..=1.).contains(time));
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    if let Some(last) = times.last_mut() { *last = 1.; }
    let start = if shared { loops.iter().flatten().next().and_then(|track| track.media_start()) } else {
        loops.iter().flatten().find_map(|track| track.media_start().filter(|&start| start == 0.))
    };
    let timing = [span[0], span[1], span[2], span[3], start.unwrap_or(-1.)];
    let mut poses = Handed { kind: 6, span: timing, rows: Vec::with_capacity(times.len()) };
    let mut fades = Handed { kind: 9, span: timing, rows: Vec::new() };
    let mut windows = Vec::new();
    let (x, y) = (frame.x + frame.width * 0.5, frame.y + frame.height * 0.5);
    let center = if apart { [0.; 2] } else { [x, y] };
    let mut still = Matrix::IDENTITY;
    for (link, run) in chain.iter().zip(&loops).filter(|_| apart) {
        let own = if run.is_some() { layout.mounted_pose(link.element, link.bounds, link.required, false, None)?.0 } else { link.still };
        still = still.concat(own.unwrap_or(Matrix::IDENTITY));
    }
    let [across, b, _, _, c, down, .., left, top, _, _] = still.0;
    let turns = turns && b == 0. && c == 0. && across * down != 0.;
    let rest = Matrix([1. / across, 0., 0., 0., 0., 1. / down, 0., 0., 0., 0., 1., 0., x, y, 0., 1.]);
    let shown = Matrix::IDENTITY.translated(-(x * across + left), -(y * down + top), 0.);
    for time in times {
        let mut total = Matrix::IDENTITY;
        let mut opacity = 1.;
        for (i, (link, track)) in chain.iter().zip(&loops).enumerate() {
            let moment = track.and_then(|track| {
                let now = span[0] + time * span[1];
                let late = track.slot_span()?[0] - track.span()?[0];
                if shared { Some(time) } else { track.progress(now - late).or((now - late < track.span()?[0]).then_some(0.)) }.map(|at| (track, at))
            });
            if ordinary {
                let (own, level) = if let Some((track, at)) = moment {
                    layout.slot_sample(link.element, link.bounds, track, at)?
                } else {
                    (link.still.unwrap_or(Matrix::IDENTITY), None)
                };
                total = total.concat(own);
                opacity *= level.unwrap_or(link.level);
                continue;
            }
            let plane = moment.and_then(|(track, at)| track.plane(at));
            let own = match plane {
                Some(_) => layout.mounted_pose(link.element, link.bounds, link.required, link.keyed, plane)?.0,
                None => link.still,
            }.unwrap_or(Matrix::IDENTITY);
            if own_window(i) && let Some((track, at)) = moment && let Some(shown) = track.window(at, [link.bounds.width, link.bounds.height]) {
                windows.push((time, within(shown.frame, link.bounds), link.bounds, own));
            }
            total = total.concat(own);
        }
        if apart { total = Matrix(rest.concat(total).concat(shown).0.map(|v| (v * 1e6).round() / 1e6)); }
        if turns { poses.rows.push((time, drawable(total, center).0.to_vec())); }
        if fades_active { fades.rows.push((time, vec![opacity.clamp(0., 1.)])); }
    }
    if ordinary && !linear_fade {
        thin(&mut poses.rows, 0.0625, &keys, corners(center, frame));
        thin(&mut fades.rows, 0.001, &keys, |level| [level[0]]);
    }
    let plain = windows.iter().all(|(_, _, _, own)| *own == Matrix::IDENTITY);
    let windows = windows.into_iter().map(|(time, rect, bounds, own)| (time, if plain {
        vec![rect.x - frame.x, rect.y - frame.y, rect.width, rect.height]
    } else {
        let (points, count) = window_points(rect, bounds, own);
        let last = count.saturating_sub(1);
        (0..keyframe_mask::MAX_VERTICES).flat_map(|i| [points[i.min(last)][0] - frame.x, points[i.min(last)][1] - frame.y]).collect()
    })).collect();
    let windows = Handed { kind: if plain { 7 } else { 8 }, span: timing, rows: windows };
    Some([poses, windows, fades].into_iter().filter(|track| track.rows.len() > 1).collect())
}

fn glide(layout: &PageLayout, ancestors: &[u32], rest: Matrix, own: Option<&Handed>, now: f64) -> Option<Handed> {
    let glides: Vec<_> = ancestors.iter().filter_map(|&index| layout.row_glide(layout.element(index as usize)?, now)).collect();
    if glides.is_empty() || own.is_some_and(|own| own.span[2] != 0. || own.span[3] > 1.) { return None }
    let spans = glides.iter().map(|(span, _)| *span).chain(own.map(|own| [own.span[0], own.span[0] + own.span[1]]));
    let [start, end] = spans.reduce(|a, b| [a[0].min(b[0]), a[1].max(b[1])])?;
    let length = end - start;
    if !length.is_finite() { return None }
    let pose = |at: f64| match own {
        Some(Handed { span, rows, .. }) if at < span[0] + span[1] => {
            let time = (at - span[0]) / span[1];
            let next = rows.partition_point(|row| row.0 <= time).clamp(1, rows.len() - 1);
            let ((a, from), (b, to)) = (&rows[next - 1], &rows[next]);
            let share = ((time - a) / (b - a)).clamp(0., 1.);
            Matrix(std::array::from_fn(|i| from[i] + (to[i] - from[i]) * share))
        }
        _ => rest,
    };
    let keys = own.iter().flat_map(|own| own.rows.iter().map(|row| (own.span[0] + row.0 * own.span[1] - start) / length));
    let mut times: Vec<_> = grid((length * SAMPLES_A_SECOND).ceil().clamp(1., MOST_SAMPLES)).chain(keys).collect();
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    let rows = times.into_iter().map(|time| {
        let at = start + time * length;
        let [x, y] = glides.iter().fold([0.; 2], |[x, y], (_, left)| { let by = left(at); [x + by.x, y + by.y] });
        (time, pose(at).concat(Matrix::IDENTITY.translated(x, y, 0.)).0.to_vec())
    }).collect();
    Some(Handed { kind: 6, span: [start, length, 0., 1., -1.], rows })
}

fn note_transitions(page: &mut Page<'_>, hosted_views: &mut HostedViews, source: u64, at: u32, is_new: bool, transitions: &[u32], longest: f64, now: f64, inspect: impl Fn(&mut Page<'_>, u32) -> Option<Frame>) -> Option<(host::HandedMotion, Vec<Way>, Vec<u64>)> {
    let (mut handed_motion, mut ways) = (host::HandedMotion::default(), Vec::with_capacity(transitions.len()));
    let session = page.snapshot().ok()?.session;
    let (instances, is_protected) = (session.instances(), protected_ancestor(session, at as usize));
    let above: Vec<_> = std::iter::successors(instances.get(at as usize), |item| instances.get(item.parent? as usize)).map(|item| item.identity.0).collect();
    let key = *above.first()?;
    for &index in transitions {
        let Some(frame) = inspect(page, index) else { continue };
        let Snapshot { session, layout, .. } = page.snapshot().ok()?;
        let (owner, own) = (session.instances().get(index as usize)?.identity.0, index == at);
        let Some(motion) = host::HostedMotion::of(session, index, longest) else { continue };
        let Some(element) = layout.element(index as usize) else { continue };
        let entrance = if own { is_new.then(Moving::default) } else { layout.entrance(element, owner >= hosted_views.seen) };
        handed_motion.grows_from_pivot |= own && is_new && motion.enter.is_some_and(|enter| enter.grows_from_pivot);
        if !hosted_views.entering.contains_key(&owner) && let Some(mut moving) = entrance {
            if moving.start().is_none() && let Some(enter) = motion.enter {
                moving = Moving::hosted(&enter, Size { width: frame.width, height: frame.height }, now, true);
            }
            if moving.moves(now) { hosted_views.entering.insert(owner, moving); }
        }
        let exit = motion.exit.filter(|_| !is_protected);
        if exit.is_some() { handed_motion.exit = Some([source, key]); }
        let pivot = if own { [frame.x + frame.width * 0.5, frame.y + frame.height * 0.5] } else { layout.pivot(element, frame) };
        ways.push(Way { owner, exit, frame, pivot, index });
    }
    Some((handed_motion, ways, above))
}

pub(super) fn shown(page: &mut Page<'_>, hosted_views: &mut HostedViews, source: u64, at: u32, now: f64) -> Option<host::HandedMotion> {
    let Snapshot { session, .. } = page.snapshot().ok()?;
    let instances = session.instances();
    let item = instances.get(at as usize)?;
    if item.kind != Kind::Media as u8 { return None }
    let transitions: Vec<_> = std::iter::successors(Some(at), |&i| instances.get(i as usize)?.parent)
        .filter(|&i| text(session, i as usize, 51).is_some_and(|text| text.contains('|'))).collect();
    let key = item.identity.0;
    if transitions.is_empty() || text(session, at as usize, 29).is_some_and(|name| name.starts_with("layer:") || name.starts_with("frames:")) {
        if let Some(view) = hosted_views.of.get_mut(&key) { view.ways.clear(); }
        return None;
    }
    let since = hosted_views.of.get(&key).map_or(now, |view| view.since);
    hosted_views.seen = u64::MAX;
    let (mut handed_motion, ways, above) = note_transitions(page, hosted_views, source, at, since == now, &transitions, f64::INFINITY, now, |page, index| page.unposed_frame(index).ok())?;
    let bounds = page.unposed_frame(at).ok()?;
    let layout = page.snapshot().ok()?.layout;
    let pad = layout.insets(layout.element(at as usize)?);
    let frame = Frame { x: bounds.x + pad.leading, y: bounds.y + pad.top, width: (bounds.width - pad.horizontal()).max(0.), height: (bounds.height - pad.vertical()).max(0.) };
    let view = HostedView { since, asked: false, gone: f64::INFINITY, frame, ways, above };
    if since == now { handed_motion.enter = hosted_views.enter(&view, now); }
    hosted_views.keep(key, view, layout, now);
    Some(handed_motion)
}

fn rounded(values: &Values<'_>, (corners, radius): (Value, f64), frame: &Frame) -> ([f64; 4], bool) {
    let field = |name| values.lookup(corners, name).ok();
    let number = |name| field(name).and_then(|value| values.double(value));
    let all = number("all").unwrap_or(radius);
    let radii = ["topLeading", "topTrailing", "bottomLeading", "bottomTrailing"].map(|name| number(name).unwrap_or(all));
    let is_continuous = matches!(field("curve"), Some(Value::String(name)) if values.string(name) == Ok("continuous"));
    (loom_render::border::fitted_corners(*frame, radii, 0., false), is_continuous)
}

fn record(page: &mut Page<'_>, now: f64, at: u32, controls: bool, apart: bool, drawn_faces: bool, still: bool, scroll: Option<u32>, mut hosted_views: Option<(&mut HostedViews, u64, bool)>, presented: &[Input<'_>], reads: &mut Reads, playback: Option<&mut PlaybackPace>, w: &mut Writer) -> Option<Placed> {
    let at = at as usize;
    let item = page.snapshot().ok()?.session.instances().get(at)?;
    let id = item.identity.0;
    w.byte(item.kind)?; w.put(&id.to_le_bytes())?;
    if !controls && item.kind == Kind::TextField as u8 && !is_hosted_field(&page.snapshot().ok()?, at) { return Some(Placed { frame: None, spot: Spot::Still }) }
    let mut found = ancestry_within(&page.snapshot().ok()?, at, controls, presented)?;
    let is_media = item.kind == Kind::Media as u8;
    let media = controls && is_media;
    if controls {
        let scroll = found.clips.iter().position(|clip| clip.kind == 2).unwrap_or(found.clips.len());
        for clip in &mut found.clips[scroll..] { if clip.kind == 1 { clip.kind = 4; } }
    }
    if media && found.clips.iter().any(|clip| matches!(clip.kind, 1 | 4)) {
        let detached = page.is_on_hidden_page(at as u32, false);
        let layout = page.snapshot().ok()?.layout;
        for clip in &mut found.clips {
            if matches!(clip.kind, 1 | 4) && layout.element(clip.owner as usize).is_some_and(|e| layout.layout.tree.is_pager(e)) {
                clip.kind = if detached { 5 } else { 4 };
            }
        }
    }
    let layout = page.snapshot().ok()?.layout;
    let cube = if is_media && !found.raised && found.scrolls.is_empty() {
        layout.cube_container(layout.element(at)?).and_then(|(container, side)| Some((layout.instance(container)?, side, container)))
    } else {
        None
    };
    let ordinary = !controls && found.moves && !found.tilts && found.matrices.is_empty()
        && found.path_scale.is_none() && cube.is_none() && found.tracks.iter().any(|&index| {
            layout.element(index as usize).is_some_and(|element| layout.slot_track(element, now).is_some())
        });
    let cube = match cube {
        Some((owner, side, container)) => Some((owner, side, container, page.unposed_frame(owner).ok()?)),
        None => None,
    };
    let is_flat = found.path_scale.is_none() && cube.is_none();
    let shown_cube = cube.filter(|_| drawn_faces);
    if shown_cube.is_some() && found.leaf_offset != [0.; 2] {
        // The cube has already replaced the leaf turn. Other shifts (including its ancestors') still apply.
        let [dx, dy] = found.leaf_offset;
        let omit = |p: &mut [f64; 2]| { p[0] -= dx; p[1] -= dy; };
        omit(&mut found.shift);
        omit(&mut found.offset_shift);
        for clip in &mut found.clips { omit(&mut clip.inside); omit(&mut clip.offset_inside); }
        if let Some(host) = &mut found.host { omit(&mut host.inside); }
    }
    let projects = shown_cube.is_some() || !found.matrices.is_empty() || found.tilts || found.turns || ordinary
        || found.moves && is_flat && found.media_scale.is_some_and(|scale| scale < 1e-6);
    let has_projection = projects && (shown_cube.is_some() || !still || found.turns || found.window || !found.matrices.is_empty());
    let moves = found.moves && !still;
    found.unsupported |= found.turns && !is_flat && shown_cube.is_none();
    let local = found.host.as_ref().filter(|_| !has_projection && cube.is_none() && found.path_scale.is_none()).map(|host| host.owner);
    let inspect = |page: &mut Page<'_>, index| {
        if has_projection || cube.is_some() && index == at as u32 { page.unposed_frame(index).ok() }
        else if found.path_scale.is_some() { page.scroll_frame(index, None).ok()? }
        else { page.resting_frame_in(index, local).ok() }
    };
    let longest = if controls { Some(MotionLimits::of(page.snapshot().ok()?.session.trust()).duration) } else { (is_media && !apart).then_some(f64::INFINITY) };
    if let Some((hosted_views, ..)) = &mut hosted_views { hosted_views.of.remove(&id); }
    let (mut ways, mut above) = (Vec::new(), Vec::new());
    let mut handed_motion = host::HandedMotion::default();
    let mut hosted_views = hosted_views.filter(|_| !found.transitions.is_empty());
    if let Some((hosted_views, source, is_new)) = &mut hosted_views && let Some(longest) = longest {
        (handed_motion, ways, above) = note_transitions(page, hosted_views, *source, at as u32, *is_new, &found.transitions, longest, now, inspect)?;
    }
    let mut frame = inspect(page, at as u32)?;
    let layout = page.snapshot().ok()?.layout;
    let element = layout.element(at)?;
    // Unsupported effects of an ancestor don't make the cube's own presented side unknown.
    // Back-facing slots stay mounted (including their player) with zero face opacity.
    let face = shown_cube.map(|(_, side, container, _)| {
        let (placed, pose, opacity) = layout.mounted_cube_side(container, side, element, frame);
        frame = placed;
        found.own = [opacity; 2];
        pose
    });
    let pad = layout.insets(element);
    let lift = layout.lifted_offset(element);
    let path_scale = found.path_scale.filter(|_| !has_projection).unwrap_or(1.);
    let keeps_bounds = media
        && !found.unsupported
        && (controls || !moves)
        && !has_projection
        && cube.is_none()
        && path_scale >= 0.;
    let scaled = if keeps_bounds && found.scales && !moves && found.path_scale.is_none() && found.host.is_none() { scaling(page, &found, 0) } else { None };
    let offset_shift = found.offset_shift;
    let steady = |rect: Frame, inside: [f64; 2]| Frame { x: rect.x - offset_shift[0] + inside[0], y: rect.y - offset_shift[1] + inside[1], ..rect };
    if let Some(shown) = scaled { frame = steady(shown.bounds(page.resting_unposed_frame(at as u32).ok()?), [0.; 2]); }
    let layout = page.snapshot().ok()?.layout;
    let scale = if let Some(shown) = scaled {
        shown.a
    } else if keeps_bounds {
        path_scale * found.media_scale.unwrap_or(1.)
    } else {
        path_scale
    };
    found.unsupported |= !still && found.media_scale.is_some() && !has_projection && !if moves { is_flat } else { keeps_bounds };
    frame.x += found.shift[0] + pad.leading * scale;
    frame.y += found.shift[1] + pad.top * scale;
    frame.width = (frame.width - pad.horizontal() * scale).max(0.);
    frame.height = (frame.height - pad.vertical() * scale).max(0.);
    let shown_frame = frame;
    let mut layer_scale = if keeps_bounds || controls && scale > 0. { scale } else { 1. };
    if layer_scale != 1. {
        let (width, height) = if keeps_bounds {
            let content = pad.placed(layout.layout.tree.n(element).frame);
            (content.width, content.height)
        } else {
            (frame.width / layer_scale, frame.height / layer_scale)
        };
        frame.x += (frame.width - width) * 0.5;
        frame.y += (frame.height - height) * 0.5;
        (frame.width, frame.height) = (width, height);
    }
    if ![frame.x, frame.y, frame.width, frame.height, layer_scale].iter().all(|v| v.is_finite()) {
        (frame, layer_scale) = (Frame::default(), 1.);
    }
    if let Some((hosted_views, _, is_new)) = hosted_views {
        let view = HostedView { since: now, asked: false, gone: f64::INFINITY, frame: Frame { x: frame.x - found.shift[0], y: frame.y - found.shift[1], ..frame }, ways, above };
        if is_new { handed_motion.enter = hosted_views.enter(&view, now); }
        hosted_views.keep(id, view, page.snapshot().ok()?.layout, now);
    }
    let center = [frame.x + frame.width * 0.5, frame.y + frame.height * 0.5];
    let (mut transform, mut matrix) = (None, face.flatten());
    if moves && !found.unsupported && !has_projection {
        let t = motion(page, &found, 0, [0.; 2])?;
        let pose = drawable(Matrix::affine(Flat([t.a, t.b, t.c, t.d, t.tx, t.ty])), center);
        if pose.0[1] != 0. || pose.0[4] != 0. { matrix = Some(pose); }
        else if found.media_scale.is_none() || pose != Matrix::IDENTITY { transform = Some(pose); }
    }
    let mut window = None;
    let mut tracks = Vec::new();
    let mut poses = Vec::new();
    if projects && (!found.unsupported || face.is_some()) {
        let mut total = Matrix::IDENTITY;
        let mut chain = Vec::with_capacity(found.ancestors.len());
        for (&index, &level) in found.ancestors.iter().zip(&found.levels) {
            let bounds = page.unposed_frame(index).ok()?;
            let layout = page.snapshot().ok()?.layout;
            let element = layout.element(index as usize)?;
            let (required, keyed) = (found.matrices.contains(&index), found.tracks.contains(&index));
            let (own, visible) = if let Some(pose) = face.filter(|_| index == at as u32) {
                (pose, true)
            } else if let Some(placed) = layout.mounted_pose(element, bounds, required, keyed || apart, None) {
                placed
            } else {
                found.unsupported = true;
                break;
            };
            if !visible {
                found.opacity = 0.;
            }
            if found.window && index == at as u32 {
                window = layout.moving_mask(element).map(|shown| (within(shown.frame, bounds), bounds, own.unwrap_or(Matrix::IDENTITY)));
            }
            if let Some(own) = own {
                total = total.concat(own);
            }
            poses.push(own.unwrap_or(Matrix::IDENTITY));
            chain.push(Link { element, bounds, still: own, required, keyed, level });
        }
        if !found.unsupported && !controls {
            let layout = page.snapshot().ok()?.layout;
            let place = if apart { Frame { x: frame.x - found.shift[0], y: frame.y - found.shift[1], ..frame } } else { frame };
            match handed(layout, &chain, found.window, &place, ordinary, apart, now) {
                Some(found) => tracks = found,
                None => found.unsupported = true,
            }
        }
        if tracks.iter().any(|track| track.kind == 7) && let Some((rect, bounds, own)) = &mut window {
            (*rect, *bounds, *own) = (frame, frame, Matrix::IDENTITY);
        }
        if still { tracks.retain(|track| track.kind == 9); }
        let composed_cube = face.is_some() && chain.len() == found.ancestors.len();
        if composed_cube || !still && !found.unsupported {
            matrix = (total != Matrix::IDENTITY).then(|| drawable(total, center));
        }
    }
    if !controls && !still && !found.unsupported {
        let own = tracks.iter().position(|track| track.kind == 6);
        let rest = matrix.or(transform).unwrap_or(Matrix::IDENTITY);
        if let Some(joined) = glide(page.snapshot().ok()?.layout, &found.ancestors, rest, own.map(|at| &tracks[at]), now) {
            if let Some(at) = own { tracks[at] = joined; } else { tracks.insert(0, joined); }
        }
    }
    let mut clips = found.clips.iter().map(|clip| inspect(page, clip.owner)).collect::<Option<Vec<_>>>()?;
    let origin = match &found.host {
        Some(host) => {
            let frame = if local.is_some() { Default::default() } else { inspect(page, host.owner)? };
            [frame.x + found.shift[0] - host.inside[0], frame.y + found.shift[1] - host.inside[1]]
        }
        None => [0., 0.],
    };
    for (clip, rect) in found.clips.iter().zip(&mut clips) {
        if scaled.is_some() && let Some(from) = found.ancestors.iter().position(|&at| at == clip.owner) && let Some(shown) = scaling(page, &found, from) {
            *rect = steady(shown.bounds(page.resting_unposed_frame(clip.owner).ok()?), clip.offset_inside);
        }
        rect.x += found.shift[0] - clip.inside[0];
        rect.y += found.shift[1] - clip.inside[1];
        let inner = found.ancestors.iter().position(|&at| at == clip.owner).unwrap_or(0);
        let part = if !controls || !found.ancestors[..inner].iter().any(|at| found.tracks.contains(at) || has_projection) { None }
            else if transform.is_some() { Some(motion(page, &found, inner, clip.offset_inside)?) }
            else if matrix.is_some() { poses.get(inner..).and_then(|outer| flat(outer.iter().fold(Matrix::IDENTITY, |all, own| all.concat(*own)))) }
            else { None };
        let whole = transform.or(matrix).and_then(flat).and_then(Affine::inverse);
        if let (Some(part), Some(back)) = (part, whole) { *rect = part.then(back).bounds(*rect); }
        rect.x -= origin[0];
        rect.y -= origin[1];
    }
    let is_plain = transform.is_none() && matrix.is_none() && window.is_none() && tracks.is_empty() && cube.is_none() && lift.is_none()
        && layer_scale == 1. && found.path_opacity.is_none() && found.path_scale.is_none() && !found.moves && handed_motion.enter.is_empty() && found.opacity * found.arrival == 1.;
    let window = window.map(|(mut rect, bounds, own)| {
        let mut path = String::new();
        if controls {
            rect.x -= origin[0];
            rect.y -= origin[1];
        } else {
            (rect, path) = pulled_back(rect, bounds, own);
        }
        (rect, path)
    });
    let origin = clips.iter().zip(&found.clips).find(|(_, clip)| controls && clip.kind != 0).map_or(origin, |(rect, _)| [origin[0] + rect.x, origin[1] + rect.y]);
    let snapshot = page.snapshot().ok()?;
    let (session, layout) = (snapshot.session, snapshot.layout);
    let mut paced = None;
    if is_media && let Some(pace) = playback && !pace.scrolls.is_empty()
        && let Some(name) = text(session, at, 29)
        && !is_still(name) && (name.starts_with("frames:") || session.instances()[at].properties.slice(session.properties())?.iter().any(|p| p.key == 170 && p.value != Value::Null)) {
        let clip = found.clips.iter().zip(&clips).filter(|(clip, _)| clip.kind != 0).fold(None::<ScrollClip>, |inner, (clip, rect)| {
            let size = layout.element(clip.owner as usize).map_or(*rect, |at| layout.layout.tree.n(at).frame);
            let (edges, transform) = (Edges::frame(*rect), Shown { a: rect.width / size.width, d: rect.height / size.height, ..Shown::IDENTITY });
            Some(inner.map_or(ScrollClip { edges, transform }, |inner| ScrollClip { edges: edges.intersect(inner.edges), ..inner }))
        });
        let shown = PlaybackPace::paced(&snapshot, layout.element(at)?, clip, shown_frame);
        let held = pace.decide(layout, id, &shown, || false) == Some(false);
        handed_motion.held = Some(held);
        paced = Some(Paced { held, ..shown });
    }
    frame.x -= origin[0];
    frame.y -= origin[1];
    let item = &session.instances()[at];
    w.u32(item.node.0)?;
    w.put(&pin(session, at).to_le_bytes())?;
    let start = w.0.len();
    w.floats(&[frame.x, frame.y, frame.width, frame.height])?;
    let rides = |owner: u32| layout.element(owner as usize).zip(scroll).is_some_and(|(e, scroll)| layout.is_inside(e, scroll));
    let mut sides = vec![start + 8];
    let placement = (media && presented.is_empty() && found.own[0].to_bits() == found.own[1].to_bits()).then_some(start..w.0.len());
    w.floats(&[found.opacity * found.arrival])?;
    let slides = controls && found.shift != [0.; 2];
    let path = layer_scale != 1. || found.path_opacity.is_some();
    w.byte(
        u8::from(found.unsupported)
        | u8::from(found.raised) << 1
        | u8::from(transform.is_some()) << 2
        | u8::from(lift.is_some()) << 3
        | u8::from(found.disabled) << 4
        | u8::from(matrix.is_some()) << 5
        | u8::from(slides) << 6
        | u8::from(path) << 7,
    )?;
    w.count(found.scrolls.len())?;
    for scroll in found.scrolls { w.u32(scroll)?; }
    let own = found.rounding.filter(|_| controls).map(|own| rounded(&session.values(), own, &frame)).filter(|(radii, _)| radii.iter().any(|&radius| radius > 0.));
    w.count(clips.len() + usize::from(own.is_some()) + usize::from(found.host.is_some()) + usize::from(window.is_some()) + tracks.len())?;
    for track in tracks { track.write(w)?; }
    if let Some((radii, is_continuous)) = own {
        w.byte(6)?;
        w.floats(&[0., 0., frame.width, frame.height])?;
        w.floats(&radii)?;
        w.byte(u8::from(is_continuous))?;
        w.byte(0)?;
    }
    if let Some((rect, path)) = window {
        w.byte(0)?;
        if !controls { w.u32(0)?; }
        w.floats(&[rect.x, rect.y, rect.width, rect.height])?;
        if controls { w.floats(&[0.; 4])?; w.byte(0)?; } else { w.floats(&[0.])?; w.value(session.values(), Value::Null, 0)?; }
        if path.is_empty() { w.byte(0)?; } else { w.byte(5)?; w.string(&path)?; }
    }
    for (clip, frame) in found.clips.iter().zip(clips) {
        w.byte(clip.kind)?;
        if !controls { w.u32(clip.depth)?; }
        if rides(clip.owner) { sides.push(w.0.len() + 8); }
        w.floats(&[frame.x, frame.y, frame.width, frame.height])?;
        if controls {
            let (radii, is_continuous) = rounded(&session.values(), (clip.corners, clip.radius), &frame);
            w.floats(&radii)?;
            w.byte(u8::from(is_continuous))?;
        } else {
            w.floats(&[clip.radius])?;
            w.value(session.values(), clip.corners, 0)?;
        }
        w.value(session.values(), clip.path, 0)?;
    }
    if let Some(host) = found.host { w.byte(3)?; w.u32(host.index)?; }
    if let Some(t) = transform { w.floats(&[t.0[12], t.0[13], t.0[0], t.0[5]])?; }
    if let Some(m) = matrix { w.floats(&m.0)?; }
    if slides { w.floats(&found.shift)?; }
    if path { w.floats(&[found.path_opacity.unwrap_or(1.), layer_scale])?; }
    w.floats(&found.own)?;
    let locals = session.instance_locals(at as u32)?;
    let actions = item.properties.slice(session.properties())?.iter().filter_map(|p| p.action);
    w.count(locals.len())?;
    for (local, &v) in locals.iter().enumerate() {
        let used = !is_media || actions.clone().any(|action| *reads.entry((action, local)).or_insert_with(|| session.action_reads(action, local)));
        w.value(session.values(), if used { v } else { Value::Null }, 0)?;
    }
    let start = w.0.len() + 4;
    w.u32(0)?;
    handed_motion.level = Some(found.opacity * found.own[1]);
    host::append_slot(session, at as u32, found.restriction, longest.map(|longest| (longest, handed_motion)), &mut w.0)?;
    let size = u32::try_from(w.0.len() - start).ok()?;
    w.0[start - 4..start].copy_from_slice(&size.to_le_bytes());
    if let Some((owner, side, _, bounds)) = cube {
        let parent = session.instances().get(owner as usize)?;
        let props = parent.properties.slice(session.properties())?;
        let state = props.iter().rev().find(|p| p.key == 183)?.value;
        w.u64(parent.identity.0)?;
        w.count(side)?;
        w.floats(&[bounds.x, bounds.y, bounds.width, bounds.height])?;
        w.value(session.values(), state, 0)?;
    }
    if let Some(paced) = &mut paced { paced.mark = start + 7; }
    let spot = if !is_plain || paced.is_some() && sides.len() > 1 { Spot::Changes } else if rides(at as u32) { Spot::Rides(sides, paced) } else { Spot::Still };
    Some(Placed { frame: placement, spot })
}

#[cfg(test)]
fn playback_grid(mode: &str) -> super::stage::Stage {
    super::stage::Stage::open(&format!(r#"ScrollView {{ VStack(spacing: 0) {{
        for row in range(0, 200) key row {{ Media("frames:cell:{mode}").frame(width: 100, height: 10) }}
    }} }}.scrollIndicators(false)"#))
}

#[cfg(test)]
fn playback_pass(stage: &mut super::stage::Stage, now: f64, step: f64) -> Vec<u32> {
    stage.time = now;
    if step != 0. { stage.wheel([100., 100.], 0., -step); }
    let mut surface = stage.surface();
    surface[5] = Input::Int(16 | 512 | 4096 | (1 << 25));
    stage.ask(&[Input::Text("render"), Input::List(&surface), Input::List(&[])]);
    playback_held(stage)
}

#[cfg(test)]
fn playback_held(stage: &super::stage::Stage) -> Vec<u32> {
    let cursor = stage.page(|live| live.media.cursor);
    slots(stage.id, cursor as i64, false);
    stage.page(|live| {
        let mut held: Vec<_> = live.media.records.values().filter(|row| row.windows(8).any(|leaf| leaf[0] == Kind::Media as u8 && leaf[5..] == [41, 0, 2]))
            .map(|row| u32::from_le_bytes(row[..4].try_into().unwrap())).collect();
        held.sort_unstable();
        held
    })
}

#[test]
fn playback_dwell_and_budget() {
    let mut grid = playback_grid("loop");
    for (now, step, held) in [(1., 0., 0..0), (1.2, 60., 20..26), (1.24, 10., 20..27), (1.279, 0., 20..27), (1.28, 1., 24..28), (1.29, 0., 26..28), (1.361, 0., 0..0)] {
        assert_eq!(playback_pass(&mut grid, now, step), held.collect::<Vec<_>>(), "{now}");
    }
    let mut still = playback_grid("paused");
    playback_pass(&mut still, 1., 0.);
    assert!(playback_pass(&mut still, 1.2, 60.).is_empty());
}

#[test]
fn playback_flick_and_departure() {
    let mut grid = playback_grid("loop");
    for (now, step, held) in [(1., 0., 0..0), (1.05, 75., 20..28), (1.131, 0., 20..28), (1.201, 0., 0..0)] {
        assert_eq!(playback_pass(&mut grid, now, step), held.collect::<Vec<_>>(), "{now}");
    }
    let mut grid = playback_grid("loop");
    playback_pass(&mut grid, 1., 0.);
    playback_pass(&mut grid, 1.2, 60.);
    assert_eq!(playback_pass(&mut grid, 1.29, 100.), (20..36).collect::<Vec<_>>());
    assert_eq!(playback_pass(&mut grid, 1.375, 0.), [20, 21, 22, 23, 24, 25, 26, 27, 28, 33, 34, 35]);
}

#[test]
fn playback_first_picture_after_controls() {
    let mut page = super::stage::Stage::open(r#"state name = "control"
        ScrollView { VStack(spacing: 0) { Media(name).frame(width: 100, height: 600) } }.scrollIndicators(false)"#);
    playback_pass(&mut page, 1., 0.);
    playback_pass(&mut page, 1.04, 100.);
    page.set("name", Input::Text("frames:first:loop"));
    assert_eq!(playback_pass(&mut page, 1.06, 40.), [0]);
    assert_eq!(playback_pass(&mut page, 1.15, 0.), [0]);
    assert_eq!(super::page_wait(page.id, 1.15, false), Some(0.));
    assert!(playback_pass(&mut page, 1.211, 0.).is_empty());
    assert!(super::page_wait(page.id, 1.211, false).unwrap() > 0.);
}

#[test]
fn playback_measures_a_scaled_list_as_it_is_shown() {
    let mut page = super::stage::Stage::open(r#"ZStack { ScrollView { VStack(spacing: 0) {
        Rect().frame(height: 180); Media("frames:scaled:loop").frame(width: 20, height: 10); Rect().frame(height: 200)
    } }.scrollIndicators(false).frame(width: 50, height: 100).scale(2) }.fillWidth().fillHeight()"#);
    for (now, step, held) in [(1., 0., 0), (1.1, 100., 1), (1.185, 0., 1), (1.26, 0., 0)] {
        assert_eq!(playback_pass(&mut page, now, step).len(), held, "{now}");
    }
}

#[test]
fn playback_the_last_display_tick_asks_for_one_more_frame() {
    let mut grid = playback_grid("loop");
    playback_pass(&mut grid, 1., 0.);
    let next = |grid: &super::stage::Stage| super::with_display(grid.id, |_, labels| labels.next_frame).unwrap();
    assert!(!next(&grid));
    grid.time = 1.05;
    grid.wheel([100., 100.], 0., -60.);
    assert_eq!(super::advance_display(grid.id, 1.051), Some(true));
    assert!(next(&grid));
    assert_eq!(playback_held(&grid), (20..26).collect::<Vec<_>>());
    assert_eq!(super::advance_display(grid.id, 1.06), Some(false));
    assert!(playback_pass(&mut grid, 1.21, 0.).is_empty());
    assert!(!next(&grid));
}

#[test]
fn hidden_controls_leave_the_other_platform_slots_live() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    for sibling in ["", r#"Media("history").id("history")"#] {
        let id = test_page(&format!(r#"state active = false
            ZStack {{
                {sibling}
                ZStack {{ Media("editor").id("field") }}.hidden(active)
            }}"#));
        for hidden in [true, false, true] {
            assert_eq!(step(id, Some(&packet(Some(hidden), None)), Output::Advance).state, crate::DONE);
            let count = u32::from(!sibling.is_empty()) + u32::from(!hidden);
            let native = queries::query(id, &[Input::Text("native"), Input::List(&[Input::Int(Kind::Media as i64)])]);
            assert_eq!(native, Some(vec![if count == 0 { 0 } else { 3 }]));
            let slots = queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
            assert_eq!(u32::from_le_bytes(slots[..4].try_into().unwrap()), count);
        }
        assert!(crate::free(id));
    }
}

#[test]
fn a_slot_in_a_presented_element_is_placed_inside_it() {
    use super::{motion_tests::test_page, queries};
    let id = test_page(r#"ZStack(alignment: .topLeading) {
        ZStack(alignment: .topLeading) {
            ZStack(alignment: .topLeading) {
                Media("page").frame(width: 100, height: 60).margin(leading: 20, top: 30)
            }.frame(width: 200, height: 120).opacity(0.5).id("inner")
        }.frame(width: 200, height: 120).margin(leading: 50, top: 40).id("window")
    }.opacity(0.5).clip()"#);
    let key = |name| {
        let handle = super::find::<super::PageHandle>(id).unwrap();
        let mut guard = handle.lock().unwrap();
        let page = &mut guard.as_mut().unwrap().page;
        let at = page.named_instance(name).unwrap();
        Input::Int(page.snapshot().unwrap().session.instances()[at as usize].identity.0 as i64)
    };
    let (window, inner) = (key("window"), key("inner"));
    let kinds = [Input::Int(Kind::Media as i64)];
    let slot = |presented: &[Input<'_>], place: [f64; 5], chain: &[u8]| {
        let request = [Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(0), Input::Bool(true), Input::List(presented)];
        let sent = queries::query(id, &request).unwrap();
        let place = place.map(f64::to_le_bytes).concat();
        let at = sent.windows(place.len()).position(|bytes| bytes == place).unwrap() + place.len() + 1 + 4;
        assert_eq!(&sent[at..][..chain.len()], chain);
    };
    slot(&[], [70., 70., 100., 60., 0.25], &[1, 0, 0, 0, 0]);
    slot(&[window], [20., 30., 100., 60., 0.5], &[1, 0, 0, 0, 3, 0, 0, 0, 0]);
    slot(&[inner], [20., 30., 100., 60., 1.], &[1, 0, 0, 0, 3, 0, 0, 0, 0]);
    slot(&[inner, window], [20., 30., 100., 60., 0.5], &[1, 0, 0, 0, 3, 1, 0, 0, 0]);
    assert!(crate::free(id));
}

#[test]
fn a_host_gets_what_cuts_its_view_in_its_own_places() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let kinds = [Input::Int(Kind::Media as i64)];
    let cut = |kind: u8, rect: [f64; 4], radii: [f64; 4], is_continuous: bool| [&[kind][..], &rect.map(f64::to_le_bytes).concat(), &radii.map(f64::to_le_bytes).concat(), &[u8::from(is_continuous), 0]].concat();
    for (media, around, place, wanted) in [
        ("", ".cornerRadius(9).clip()", [30., 20.], vec![cut(0, [10., 5., 100., 60.], [9.; 4], false)]),
        ("", ".cornerRadius(80).clip()", [30., 20.], vec![cut(0, [10., 5., 100., 60.], [30.; 4], false)]),
        ("", r#".cornerRadius(topLeading: 12, topTrailing: 40, bottomLeading: 0, bottomTrailing: 7, curve: "continuous").clip()"#, [30., 20.], vec![cut(0, [10., 5., 100., 60.], [12., 30., 0., 7.], true)]),
        (".cornerRadius(50)", "", [30., 20.], vec![cut(6, [0., 0., 40., 30.], [15.; 4], false)]),
        (".cornerRadius(4)", ".cornerRadius(9).clip()", [30., 20.], vec![cut(6, [0., 0., 40., 30.], [4.; 4], false), cut(0, [10., 5., 100., 60.], [9.; 4], false)]),
        ("", ".cornerRadius(9)", [30., 20.], vec![]),
    ] {
        let id = test_page(&format!(r#"ZStack(alignment: .topLeading) {{
            ZStack(alignment: .topLeading) {{ Media("m").frame(width: 40, height: 30){media}.margin(leading: 20, top: 15) }}
                .frame(width: 100, height: 60, alignment: .topLeading){around}.margin(leading: 10, top: 5)
        }}.fillWidth().fillHeight()"#));
        assert_eq!(step(id, Some(&packet(None, None)), Output::Advance).state, crate::DONE);
        let sent = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(0), Input::Bool(true)]).unwrap();
        assert_eq!(sent[45..61], place.map(f64::to_le_bytes).concat(), "{media} {around}");
        assert_eq!(sent[90..94], (wanted.len() as u32).to_le_bytes(), "{media} {around}");
        let wanted = wanted.concat();
        assert_eq!(sent[94..][..wanted.len()], wanted, "{media} {around}");
        assert!(crate::free(id));
    }
    for (inner, outer, kinds_sent) in [("", ".horizontal", [1, 0]), ("", ".vertical", [2, 0]), (".vertical", ".horizontal", [2, 4]), (".horizontal", ".vertical", [1, 2])] {
        let view = r#"Media("m").frame(width: 40, height: 30)"#;
        let inside = if inner.is_empty() { view.to_string() } else { format!("ScrollView({inner}) {{ {view} }}.frame(width: 80, height: 50)") };
        let id = test_page(&format!("ScrollView({outer}) {{ {inside} }}.frame(width: 100, height: 60)"));
        assert_eq!(step(id, Some(&packet(None, None)), Output::Advance).state, crate::DONE);
        let sent = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(0), Input::Bool(true)]).unwrap();
        let scrolls = usize::from(!inner.is_empty()) + 1;
        let first = 94 + scrolls * 4;
        assert_eq!(sent[first - 4..first], (scrolls as u32).to_le_bytes(), "{inner} {outer}");
        assert_eq!([sent[first], if scrolls == 2 { sent[first + 67] } else { 0 }], kinds_sent, "{inner} {outer}");
        assert!(crate::free(id));
    }
}

#[test]
fn a_presented_row_stays_in_its_host_while_its_list_scrolls_away() {
    use super::{Output, motion_tests::test_page, perform, queries};
    let id = test_page(r#"ZStack(alignment: .topLeading) { ScrollView { VStack(alignment: .leading, spacing: 0) { for i in range(0, 10) key i {
        ZStack(alignment: .topLeading) { Media("m").frame(width: 20, height: 10).margin(leading: 5, top: 3) }
            .frame(width: 100, height: 40, alignment: .topLeading).id("row" + str(i))
    } } }.frame(width: 100, height: 200).id("list") }.fillWidth().fillHeight()"#);
    let row = {
        let handle = super::find::<super::PageHandle>(id).unwrap();
        let mut guard = handle.lock().unwrap();
        let live = guard.as_mut().unwrap();
        let list = live.page.named_instance("list").unwrap();
        perform(live, live.surface, &[], &[loom_runtime::page::Scroll { instance: list, distance: 60. }], Output::Advance).unwrap();
        let row = live.page.named_instance("row1").unwrap();
        Input::Int(live.page.snapshot().unwrap().session.instances()[row as usize].identity.0 as i64)
    };
    let kinds = [Input::Int(Kind::Media as i64)];
    let tops = |presented: &[Input<'_>]| {
        let sent = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(0), Input::Bool(true), Input::List(presented)]).unwrap();
        [-17., 3., 23., 63.].map(|top| {
            let place = [5., top, 20., 10., 1.].map(f64::to_le_bytes).concat();
            sent.windows(place.len()).filter(|bytes| *bytes == place).count()
        })
    };
    assert_eq!(tops(&[]), [1, 0, 1, 1]);
    assert_eq!(tops(&[row]), [0, 1, 1, 1]);
    assert!(crate::free(id));
}

#[test]
fn every_host_learns_which_side_of_a_cube_its_view_is_on() {
    use super::{motion_tests::test_page, queries};
    let id = test_page(r#"ZStack(alignment: .topLeading) {
        ZStack(alignment: .topLeading) {
            for side in ["a", "b"] key side { Media(side).frame(width: 200, height: 120).id(side) }
        }.frame(width: 200, height: 120).cube(["progress": 0.3, "direction": "left", "settle": true]).margin(leading: 50, top: 40).id("cube")
    }"#);
    let cube = {
        let handle = super::find::<super::PageHandle>(id).unwrap();
        let mut guard = handle.lock().unwrap();
        let page = &mut guard.as_mut().unwrap().page;
        let at = page.named_instance("cube").unwrap();
        page.snapshot().unwrap().session.instances()[at as usize].identity.0
    };
    let kinds = [Input::Int(Kind::Media as i64)];
    for controls in [false, true] {
        let sent = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(0), Input::Bool(controls)]).unwrap();
        for side in [0u32, 1] {
            let face = [&cube.to_le_bytes()[..], &side.to_le_bytes(), &[50., 40., 200., 120.].map(f64::to_le_bytes).concat()].concat();
            assert_eq!(sent.windows(face.len()).filter(|bytes| *bytes == face).count(), 1, "{controls} {side}");
        }
    }
    assert!(crate::free(id));
}

#[test]
fn a_slot_tells_its_own_opacity_apart_from_the_one_of_its_parents() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    for (fade, middle) in [("", 0.), (r#".animation(duration: 1, curve: "linear")"#, 0.5)] {
        let id = test_page(&format!(r#"state silent = false
            ZStack {{ ZStack {{
                Media("on").opacity(silent ? 0 : 1){fade}.id("on")
                Media("off").opacity(silent ? 1 : 0).id("off")
            }}.opacity(0.5) }}.opacity(0.4)"#));
        let opacities = || {
            let handle = super::find::<super::PageHandle>(id).unwrap();
            let mut guard = handle.lock().unwrap();
            let page = &mut guard.as_mut().unwrap().page;
            ["on", "off"].map(|name| {
                let at = page.named_instance(name).unwrap();
                let found = ancestry(&page.snapshot().unwrap(), at as usize).unwrap();
                assert!((found.opacity - 0.2).abs() < 1e-9);
                found.own
            })
        };
        let sent = || {
            let slots = queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
            opacities().iter().all(|own| slots.windows(16).any(|bytes| bytes == own.map(f64::to_le_bytes).concat()))
        };
        assert_eq!(opacities(), [[1., 1.], [0., 0.]]);
        assert!(sent());
        assert_eq!(step(id, Some(&packet(Some(true), None)), Output::Advance).state, crate::DONE);
        for (time, level) in [(0., if fade.is_empty() { 0. } else { 1. }), (0.5, middle), (1.5, 0.)] {
            let time = [b"LPI0".as_slice(), &f64::to_le_bytes(time)].concat();
            assert_eq!(step(id, Some(&time), Output::Advance).state, crate::DONE);
            assert_eq!(opacities(), [[0., level], [1., 1.]], "{fade}");
            assert!(sent());
        }
        assert!(crate::free(id));
    }
}

#[test]
fn a_slot_fades_with_the_element_around_it() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let id = test_page(r#"state silent = false
        ZStack { ZStack { Media("on") }.opacity(silent ? 0 : 1).animation(duration: 1, curve: "linear") }.opacity(silent ? 0.5 : 1)"#);
    let kinds = [Input::Int(Kind::Media as i64)];
    let sent = || {
        let slots = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(0), Input::Bool(true)]).unwrap();
        f64::from_le_bytes(slots[77..85].try_into().unwrap())
    };
    assert_eq!(sent(), 1.);
    assert_eq!(step(id, Some(&packet(Some(true), None)), Output::Advance).state, crate::DONE);
    for (time, level) in [(0., 0.5), (0.5, 0.25), (1.5, 0.)] {
        let time = [b"LPI0".as_slice(), &f64::to_le_bytes(time)].concat();
        assert_eq!(step(id, Some(&time), Output::Advance).state, crate::DONE);
        assert_eq!(sent(), level);
    }
    assert!(crate::free(id));
}

#[test]
fn a_page_without_a_layout_has_no_slots_until_its_first_step() {
    use super::{Output, motion_tests::{packet, test_document}, queries, step};
    let document = test_document(r#"ZStack { Media("a").id("a") Media("b").id("b") }"#);
    let id = super::host::tests::deferred_document(&document, 1);
    let count = || {
        let slots = queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
        u32::from_le_bytes(slots[..4].try_into().unwrap())
    };
    assert_eq!(count(), 0);
    assert_eq!(step(id, Some(&packet(None, None)), Output::Advance).state, crate::DONE);
    assert_eq!(count(), 2);
    assert!(crate::free(id));
}

#[test]
fn an_editor_in_a_transitioning_bar_mounts_and_leaves_with_the_bar() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    for transition in ["|slideBottom/0.15/easeOutCirc", "fade/0.2|fade/0.2"] {
        let id = test_page(&format!(r#"state active = false
            ZStack {{
                if active {{
                    ZStack {{ Media("editor").frame(width: 240, height: 30).id("field") }}
                        .transition("{transition}").id("bar")
                }}
            }}"#));
        for active in [true, false, true] {
            assert_eq!(step(id, Some(&packet(Some(active), None)), Output::Advance).state, crate::DONE);
            let native = queries::query(id, &[Input::Text("native"), Input::List(&[Input::Int(Kind::Media as i64)])]);
            assert_eq!(native, Some(vec![if active { 3 } else { 0 }]), "{transition}");
            let slots = queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
            assert_eq!(u32::from_le_bytes(slots[..4].try_into().unwrap()), u32::from(active));
        }
        assert!(crate::free(id));
    }
}

#[test]
fn a_view_comes_in_together_with_its_page_and_the_clip_of_the_page_stays() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let id = test_page(r#"state active = false
        ZStack(alignment: .topLeading) {
            if active {
                ZStack(alignment: .topLeading) { Media("film").frame(width: 100, height: 60).offset(x: 40) }
                    .frame(width: 400, height: 300).id("new")
            } else { Rect().frame(width: 400, height: 300).id("old") }
        }.frame(width: 400, height: 300).clip().contentTransition("pushFromRight")"#);
    let film = |seconds: f64| {
        let time = [b"LPI0".as_slice(), &seconds.to_le_bytes()].concat();
        assert_eq!(step(id, Some(&time), Output::Advance).state, crate::DONE);
        let slot = queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
        let [x, opacity, clip] = [25, 57, 79].map(|at| f64::from_le_bytes(slot[at..at + 8].try_into().unwrap()));
        (x, opacity, clip)
    };
    for active in [false, true] {
        assert_eq!(step(id, Some(&packet(Some(active), None)), Output::Advance).state, crate::DONE);
    }
    let still = film(9.).2;
    for active in [false, true] {
        assert_eq!(step(id, Some(&packet(Some(active), None)), Output::Advance).state, crate::DONE);
    }
    let [first, middle, end] = [0.01, 0.1, 9.].map(film);
    assert!(first.0 > middle.0 && middle.0 > end.0 && first.0 > end.0 + 300., "{first:?} {middle:?} {end:?}");
    assert!(first.1 < 1. && end.1 == 1., "{first:?} {middle:?} {end:?}");
    assert_eq!([first.2, middle.2, end.2], [still; 3]);
    assert!(crate::free(id));
}

#[test]
fn an_editor_only_follows_keyframes_with_samples() {
    for (opacity, moving) in [("[]", false), ("[0, 1]", true)] {
        let id = super::motion_tests::test_page(&format!(r#"ZStack {{
            Media("editor").frame(width: 90, height: 28).id("editor")
        }}.keyframes(opacity: {opacity}, duration: 0.2, curve: "easeOut", restart: 0)"#));
        {
            let page = super::find::<super::PageHandle>(id).unwrap();
            let guard = page.lock().unwrap();
            let page = guard.as_ref().unwrap().page.snapshot().unwrap();
            let at = page.session.instances().iter().position(|item| item.kind == Kind::Media as u8).unwrap();
            assert_eq!(ancestry(&page, at).unwrap().moves, moving);
        }
        assert!(crate::free(id));
    }
}

#[test]
fn a_slot_follows_the_scroll_path_of_its_parent_between_page_updates() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let id = test_page(r#"ZStack(alignment: .topLeading) {
        ZStack(alignment: .topLeading) { Media("part").frame(width: 20, height: 40).offset(x: 10) }
            .frame(width: 40, height: 40).offset(y: 100)
            .scrollPath(offset: 0, at: [0, 200], y: [100, 20], scale: [1, 0.5], opacity: [1, 0.25])
    }.fillWidth().fillHeight()"#);
    for (offset, expected) in [(0, [10., 100., 20., 40., 1.]), (200, [5., 20., 10., 20., 0.25]), (0, [10., 100., 20., 40., 1.])] {
        queries::query(id, &[Input::Text("scrollPathPage"), Input::Int(offset)]).unwrap();
        assert_eq!(step(id, Some(&packet(None, None)), Output::Advance).state, crate::DONE);
        let bytes = queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
        let component = |i: usize| f64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        assert_eq!([25, 33, 41, 49, 57].map(component), expected);
        assert_eq!(bytes[65] & 128 != 0, offset != 0);
        if offset != 0 { assert_eq!(component(74), 0.25); }
    }
    assert!(crate::free(id));
}

#[test]
fn mirrored_media_keeps_its_offset_in_the_control_frame() {
    use super::{Output, motion_tests::test_page, queries, step};
    for scale in [".scaleX(-1)", ".scaleY(-1)", ".scale(x: -1, y: -1)"] {
        let id = test_page(&format!(r#"ZStack(alignment: .topLeading) {{
            Media("video").frame(width: 40, height: 24){scale}.offset(x: 20, y: 10)
        }}.fillWidth().fillHeight()"#));
        let bytes = [b"LPI0".as_slice(), &1_f64.to_le_bytes()].concat();
        assert_eq!(step(id, Some(&bytes), Output::Advance).state, crate::DONE);
        let kinds = [Input::Int(Kind::Media as i64)];
        let b = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(0), Input::Bool(true)]).unwrap();
        let slot = &b[24..];
        let number = |i: usize| f64::from_le_bytes(slot[i..i + 8].try_into().unwrap());
        assert_eq!([21, 29, 37, 45].map(number), [20., 10., 40., 24.], "{scale}");
        assert!(crate::free(id));
    }
}


#[test]
fn a_scaled_media_layer_keeps_its_drawing_bounds_even_at_zero() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let id = test_page(r#"state half = true
        ZStack(alignment: .topLeading) {
            Media("card").frame(width: 40, height: 24).padding(h: 4)
                .scale(half ? 0.5 : 0.0).anchor(.topLeading)
        }.fillWidth().fillHeight()"#);
    let kinds = [Input::Int(Kind::Media as i64)];
    let changes = |since| queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(since), Input::Bool(true)]).unwrap();
    let mut cursor = 0;
    for (half, scale, x, y) in [(true, 0.5, -4., -6.), (false, 0., -12., -12.), (true, 0.5, -4., -6.)] {
        assert_eq!(step(id, Some(&packet(Some(half), None)), Output::Advance).state, crate::DONE);
        let b = changes(cursor);
        cursor = i64::from_le_bytes(b[..8].try_into().unwrap());
        assert_eq!(changes(cursor).len(), 16);
        let slot = &b[24..];
        let number = |i: usize| f64::from_le_bytes(slot[i..i + 8].try_into().unwrap());
        assert_eq!([21, 29, 37, 45].map(number), [x, y, 32., 24.]);
        assert_eq!(slot[61] & 1, 0);
        assert_ne!(slot[61] & 128, 0);
        assert_eq!(number(78), scale);
    }
    assert!(crate::free(id));
}

#[test]
fn a_media_scale_composes_with_the_parent_scroll_path() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let id = test_page(r#"ZStack(alignment: .topLeading) {
        ZStack(alignment: .topLeading) {
            Media("part").frame(width: 20, height: 40).scale(0.5).anchor(.topLeading)
        }.frame(width: 40, height: 40).offset(y: 100)
            .scrollPath(offset: 0, at: [0, 200], y: [100, 20], scale: [1, 0.5], opacity: [1, 0.25])
    }.fillWidth().fillHeight()"#);
    queries::query(id, &[Input::Text("scrollPathPage"), Input::Int(200)]).unwrap();
    assert_eq!(step(id, Some(&packet(None, None)), Output::Advance).state, crate::DONE);
    let kinds = [Input::Int(Kind::Media as i64)];
    let slot = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(0), Input::Bool(true)]).unwrap();
    let number = |i: usize| f64::from_le_bytes(slot[i..i + 8].try_into().unwrap());
    assert_eq!(slot[85] & 1, 0);
    assert_eq!([45, 53, 61, 69, 94, 102].map(number), [-7.5, 5., 20., 40., 0.25, 0.25]);
    let flat = queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
    let number = |i: usize| f64::from_le_bytes(flat[i..i + 8].try_into().unwrap());
    assert_eq!([25, 33, 41, 49].map(number), [0., 20., 5., 10.]);
    assert!(crate::free(id));
}

#[test]
fn a_scaled_media_layer_keeps_its_drawing_bounds_under_keyframes() {
    use super::{
        Output,
        motion_tests::{packet, test_page},
        queries, step,
    };
    for (keys, pose) in [
        ("", None),
        (".keyframes(scale: [1, 1], times: [0, 1], duration: 1)", None),
        (".keyframes(x: [6, 6], times: [0, 1], duration: 1)", Some([3., 0., 1., 1.])),
    ] {
        let id = test_page(&format!(
            r#"ZStack(alignment: .topLeading) {{
            ZStack {{ ZStack {{ Media("code").frame(width: 40, height: 24) }}{keys} }}.frame(width: 40, height: 24).scale(0.5).offset(x: 20, y: 10)
        }}.fillWidth().fillHeight()"#
        ));
        assert_eq!(
            step(id, Some(&packet(None, None)), Output::Advance).state,
            crate::DONE
        );
        let kinds = [Input::Int(Kind::Media as i64)];
        let bytes = queries::query(
            id,
            &[
                Input::Text("mediaSlots"),
                Input::List(&kinds),
                Input::Int(0),
                Input::Bool(true),
            ],
        )
        .unwrap();
        let slot = &bytes[24..];
        let number = |i: usize| f64::from_le_bytes(slot[i..i + 8].try_into().unwrap());
        assert_eq!([21, 29, 37, 45].map(number), [20., 10., 40., 24.], "{keys}");
        assert_eq!(slot[61] & 132, if pose.is_some() { 132 } else { 128 }, "{keys}");
        if let Some(pose) = pose { assert_eq!([70, 78, 86, 94].map(number), pose, "{keys}"); }
        let path = if pose.is_some() { 102 } else { 70 };
        assert_eq!([path, path + 8].map(number), [1., 0.5], "{keys}");
        assert!(crate::free(id));
    }
}

#[test]
fn a_hosted_matrix_anchors_at_the_parent_and_composes_inside_out() {
    use super::{motion_tests::test_page, queries};
    let id = test_page(r#"ZStack {
        VStack { Media("card").frame(width: 100, height: 60) }
            .transform(matrix: [1, 0, 0, 1, 30, 0])
    }.transform(matrix: [1, 0, 0, 1, 0, 14])"#);
    let packet = queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
    assert_eq!(packet[65] & 33, 32);
    let component = |index: usize| f64::from_le_bytes(packet[74 + index * 8..82 + index * 8].try_into().unwrap());
    assert_eq!((component(12), component(13)), (30., 14.));
    assert!(crate::free(id));
}

#[test]
fn a_hosted_editor_gets_the_target_once_while_the_drawn_slot_follows_the_offset() {
    use super::{Output, motion_tests::{hosted, packet, test_page}, queries, step};
    for transition in ["", r#".transition("none|none")"#] {
        let id = hosted(test_page(&format!(r#"state focused = false
            ZStack(alignment: .topLeading) {{
                Media("editor").frame(width: 219, height: 21).offset(x: focused ? 33 : 111, y: 7).id("editor")
                    {transition}.animation(duration: focused ? 0.2 : 0, curve: "easeOut")
            }}.fillWidth().fillHeight()"#)));
        let position = || {
            let slot = queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
            f64::from_le_bytes(slot[25..33].try_into().unwrap())
        };
        assert_eq!(position(), 111.);
        assert_eq!(step(id, Some(&packet(Some(true), None)), Output::Advance).state, crate::DONE);
        let mut previous = if transition.is_empty() { 111. } else { 33. };
        assert_eq!(position(), previous);
        for tick in 0..=25 {
            let time = [b"LPI0".as_slice(), &(tick as f64 / 120.).to_le_bytes()].concat();
            assert_eq!(step(id, Some(&time), Output::Advance).state, crate::DONE);
            let x = position();
            assert!((33.0..=previous).contains(&x), "tick {tick}: {previous} to {x}");
            if transition.is_empty() && tick == 12 { assert!(x > 33. && x < 111.); }
            previous = x;
        }
        assert_eq!(previous, 33.);
        assert!(crate::free(id));
    }
}

#[test]
fn a_hosted_offset_moves_inside_a_stationary_rounded_clip() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let id = test_page(r#"state lifted = false
        ZStack {
            Media("a").fillWidth().fillHeight().offset(y: lifted ? 60 : 0).animation(duration: 0.4, curve: "easeOut").id("a")
        }.fillWidth().fillHeight().cornerRadius(18).clip()"#);
    let sample = |time: f64| {
        let bytes = [b"LPI0".as_slice(), &time.to_le_bytes()].concat();
        assert_eq!(step(id, Some(&bytes), Output::Advance).state, crate::DONE);
        let slot = queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
        let y = |frame: usize| f64::from_le_bytes(slot[frame + 8..frame + 16].try_into().unwrap());
        (y(25), y(79))
    };
    assert_eq!(step(id, Some(&packet(Some(true), None)), Output::Advance).state, crate::DONE);
    let (first, mid, end) = (sample(0.), sample(0.1), sample(0.5));
    assert_eq!(first, (0., 0.));
    assert!(mid.0 > 0. && mid.0 < 60. && mid.1 == 0., "{mid:?}");
    assert_eq!(end, (60., 0.));
    assert!(crate::free(id));
}

#[test]
fn every_clipping_ancestor_narrows_a_hosted_view_in_a_scroll_view() {
    let id = super::motion_tests::test_page(r#"ZStack(alignment: .topLeading) {
        ZStack(alignment: .topLeading) {
            ZStack(alignment: .topLeading) {
                ScrollView { Media("list").frame(width: 200, height: 300) }.frame(width: 200, height: 100)
            }.frame(width: 400, height: 40).clip().margin(leading: 20, top: 30)
        }.frame(width: 150, height: 300).clip()
    }.fillWidth().fillHeight()"#);
    let slot = super::queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
    let [mut left, mut top, mut right, mut bottom] = [f64::NEG_INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::INFINITY];
    for rect in [[0., 0., 150., 300.], [20., 30., 400., 40.], [20., 30., 200., 100.]] {
        let bytes = rect.map(f64::to_le_bytes).concat();
        assert_eq!(slot[66..].windows(32).filter(|part| *part == bytes).count(), 1, "{rect:?}");
        [left, top] = [left.max(rect[0]), top.max(rect[1])];
        [right, bottom] = [right.min(rect[0] + rect[2]), bottom.min(rect[1] + rect[3])];
    }
    assert_eq!([left, top, right - left, bottom - top], [20., 30., 130., 40.]);
    assert_eq!(slot[25..57], [20f64, 30., 200., 300.].map(f64::to_le_bytes).concat());
    assert!(crate::free(id));
}

#[test]
fn native_results_follow_the_displayed_keyframe_geometry_and_opacity() {
    let id = super::motion_tests::test_page(r#"VStack(spacing: 0) {
        Rect().fillWidth().frame(height: 30)
        Media("results").fillWidth().grow().id("list")
    }.fillWidth().opacity(1).keyframes(opacity: [0.2, 1], scale: [1.1, 1], y: [15, 0], duration: 0.4, curve: "linear")"#);
    let sample = |seconds: f64| {
        let time = [b"LPI0".as_slice(), &seconds.to_le_bytes()].concat();
        assert_eq!(super::step(id, Some(&time), super::Output::Advance).state, crate::DONE);
        let handle = super::find::<super::PageHandle>(id).unwrap();
        let mut guard = handle.lock().unwrap();
        let page = &mut guard.as_mut().unwrap().page;
        let at = page.named_instance("list").unwrap();
        let found = ancestry(&page.snapshot().unwrap(), at as usize).unwrap();
        let frame = page.inspected_frame(at).unwrap();
        assert!(!found.unsupported);
        (motion(page, &found, 0, [0.; 2]).unwrap().bounds(frame), found.opacity, found.moves)
    };
    let start = sample(0.);
    let mid = sample(0.2);
    let end = sample(0.5);
    assert!(start.0.width > mid.0.width && mid.0.width > end.0.width, "{start:?} {mid:?} {end:?}");
    assert!(start.1 < mid.1 && mid.1 < end.1, "{start:?} {mid:?} {end:?}");
    assert_eq!(end.0.y, 30.);
    assert!(crate::free(id));
}

#[test]
fn requested_platform_controls_share_the_media_order_and_content_bounds() {
    use super::{motion_tests::test_page, queries};
    let id = test_page(r#"VStack { Media("card").frame(width: 100, height: 50).padding(h: 10).id("card")
        Segments(titles: ["A", "B"], selected: 0).padding(h: 10).fillWidth().id("tabs") }"#);
    let kinds = [Input::Int(Kind::Media as i64), Input::Int(Kind::Segments as i64)];
    assert_eq!(queries::query(id, &[Input::Text("native"), Input::List(&kinds)]), Some(vec![3]));
    for (name, kind) in [("card", kinds[0]), ("tabs", kinds[1])] {
        let frame = queries::query(id, &[Input::Text("frame"), Input::Text(name)]).unwrap();
        let slot = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&[kind])]).unwrap();
        assert_eq!(slot[..4], 1u32.to_le_bytes());
        let coord = |b: &[u8], index: usize| f64::from_le_bytes(b[index..index + 8].try_into().unwrap());
        assert_eq!(coord(&slot, 25), coord(&frame, 0) + 10.);
        assert_eq!(coord(&slot, 41), coord(&frame, 16) - 20.);
    }
    let slots = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds)]).unwrap();
    assert_eq!(slots[..4], 2u32.to_le_bytes());
    assert_eq!(slots[4], Kind::Media as u8);
    assert!(crate::free(id));
}

#[test]
fn disabled_rows_keep_their_icons_and_the_other_native_slots() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let id = test_page(r#"state active = false
        VStack {
            Button { Media("copy") }.disabled(active)
            Media("other")
        }"#);
    for disabled in [true, false, true] {
        assert_eq!(step(id, Some(&packet(Some(disabled), None)), Output::Advance).state, crate::DONE);
        let native = queries::query(id, &[Input::Text("native"), Input::List(&[Input::Int(Kind::Media as i64)])]);
        assert_eq!(native, Some(vec![3]));
        let slots = queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
        assert_eq!(slots[..4], 2u32.to_le_bytes());
        assert_eq!(slots[65] & 16 != 0, disabled);
    }
    assert!(crate::free(id));
}

#[test]
fn a_row_change_sends_only_the_slots_that_use_it() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    for (tap, sent) in [("", 0), (".onTap { edited = !on }", 2)] {
        let id = test_page(&format!(r#"state edited = false
            ZStack {{
                for on in [edited] key 1 {{
                    ZStack {{
                        Media("photo").frame(width: 80, height: 60){tap}
                        Media("avatar").frame(width: 40, height: 40){tap}
                    }}
                }}
            }}"#));
        let changes = |since| queries::query(id, &[Input::Text("mediaSlots"), Input::List(&[Input::Int(Kind::Media as i64)]), Input::Int(since), Input::Bool(true)]).unwrap();
        let count = |b: &[u8]| u32::from_le_bytes(b[8..12].try_into().unwrap());
        let first = changes(0);
        assert_eq!(count(&first), 2);
        assert_eq!(step(id, Some(&packet(Some(true), None)), Output::Advance).state, crate::DONE);
        assert_eq!(count(&changes(i64::from_le_bytes(first[..8].try_into().unwrap()))), sent);
        assert!(crate::free(id));
    }
}

#[test]
fn changed_slots_follow_occurrences_and_release_once() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let id = test_page(r#"state swap = false
        ZStack {
            ZStack {
                for key in (swap ? [2, 1] : [1, 2]) key key {
                    Media("child").frame(width: 80 + key, height: 60).id("same")
                }
            }.clip()
            if !swap { Media("composer:field").frame(width: 100, height: 24) }
        }"#);
    let nodes = super::with_page_snapshot(id, |s| s.session.instances().iter().take(5).map(|r| Input::Int(r.node.0.into())).collect::<Vec<_>>()).unwrap();
    let frame = |key| queries::query(id, &[Input::Text("frame"), Input::List(&[
        nodes[0], Input::Int(0), Input::Null, nodes[1], Input::Int(0), Input::Null,
        nodes[2], Input::Int(0), Input::Null, nodes[3], Input::Int(-1), Input::Int(key), nodes[4], Input::Int(0), Input::Null,
    ])]);
    let width = |key| f64::from_le_bytes(frame(key).unwrap()[16..24].try_into().unwrap());
    assert_eq!((width(1), width(2)), (81., 82.));
    assert_eq!(frame(3), None);
    let kinds = [Input::Int(Kind::Media as i64)];
    let changes = |since| queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(since), Input::Bool(false)]).expect("slot changes");
    let read = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i+4].try_into().unwrap()) as usize;
    let cursor = |b: &[u8]| i64::from_le_bytes(b[..8].try_into().unwrap());
    let ids = |b: &[u8]| {
        let mut pos = 16 + read(b, 12) * 8;
        let mut result = vec![];
        for _ in 0..read(b, 8) {
            let size = read(b, pos);
            result.push((read(b, pos + 4), u64::from_le_bytes(b[pos+9..pos+17].try_into().unwrap())));
            pos += 4 + size;
        }
        assert_eq!(pos, b.len());
        result
    };
    let first = changes(0);
    let a = ids(&first);
    assert_eq!(a.len(), 3);
    assert_ne!(a[0].1, a[1].1);
    assert_eq!(changes(cursor(&first)).len(), 16);
    assert_eq!(step(id, Some(&packet(Some(true), None)), Output::Advance).state, crate::DONE);
    assert_eq!((width(1), width(2)), (81., 82.));
    let second = changes(cursor(&first));
    assert_eq!(read(&second, 12), 1);
    assert_eq!(second[16..24], a[2].1.to_le_bytes());
    assert_eq!(ids(&second), [(0, a[1].1), (1, a[0].1)]);
    assert_eq!(changes(cursor(&second)).len(), 16);
    assert_eq!(step(id, Some(&packet(Some(false), None)), Output::Advance).state, crate::DONE);
    let last = changes(cursor(&second));
    let b = ids(&last);
    assert_eq!(b[..2], a[..2]);
    assert_eq!(b[2].0, 2);
    assert_ne!(b[2].1, a[2].1);
    assert_eq!(read(&last, 12), 0);
    let stale = changes(cursor(&second));
    assert_eq!(read(&stale, 12), u32::MAX as usize);
    assert_eq!(read(&stale, 8), b.len());
    assert!(crate::free(id));
}

#[test]
fn the_host_never_gets_an_unshielded_child_of_a_closed_group() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let id = test_page(r#"state closed = false
        ZStack {
            ZStack { Media("private:child").preventsCapture(false) }.preventsCapture(closed)
            Media("composer:field")
        }"#);
    let kinds = [Input::Int(Kind::Media as i64)];
    for controls in [true, false] {
        let mut cursor = 0;
        for (closed, mounted, removed) in [(false, 2, 0), (true, 1, 1), (true, 0, 0), (false, 2, 0)] {
            assert_eq!(step(id, Some(&packet(Some(closed), None)), Output::Advance).state, crate::DONE);
            let b = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(cursor), Input::Bool(controls)]).unwrap();
            assert_eq!(u32::from_le_bytes(b[8..12].try_into().unwrap()), mounted);
            if cursor != 0 { assert_eq!(u32::from_le_bytes(b[12..16].try_into().unwrap()), removed); }
            if closed { assert!(!b.windows(13).any(|s| s == b"private:child")); }
            cursor = i64::from_le_bytes(b[..8].try_into().unwrap());
        }
    }
    assert!(crate::free(id));
}

#[test]
fn only_a_host_that_shields_gets_a_protected_slot_and_it_is_marked() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    for (own, around) in [(".preventsCapture(closed)", ""), ("", ".preventsCapture(closed)"), (".preventsCapture(false)", ".preventsCapture(closed)")] {
        let id = test_page(&format!(r#"state closed = false
            ZStack {{
                ZStack {{ ZStack {{ Media("private:child"){own} }} }}{around}
                Media("public:child")
            }}"#));
        let kinds = [Input::Int(Kind::Media as i64)];
        for controls in [true, false] {
            for host in [&[][..], &[Input::Bool(false)], &[Input::Bool(true)]] {
                let shields = matches!(host, [Input::Bool(true)]);
                let mut cursor = 0;
                for (closed, given, removed) in [(false, 2, 0), (true, 1, usize::from(!shields)), (true, 0, 0), (false, if shields { 1 } else { 2 }, 0)] {
                    assert_eq!(step(id, Some(&packet(Some(closed), None)), Output::Advance).state, crate::DONE);
                    let request = [&[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(cursor), Input::Bool(controls), Input::List(&[])][..], host].concat();
                    let sent = queries::query(id, &request).unwrap();
                    let case = format!("{own} {around} {controls} {shields} {closed}");
                    let count = |at: usize| u32::from_le_bytes(sent[at..at + 4].try_into().unwrap()) as usize;
                    if cursor != 0 { assert_eq!((count(8), count(12)), (given, removed), "{case}"); }
                    let (mut at, mut private) = (16 + if cursor == 0 { 0 } else { removed * 8 }, 0);
                    while at < sent.len() {
                        let slot = &sent[at + 4..at + 4 + count(at)];
                        at += 4 + slot.len();
                        let is_private = slot.windows(13).any(|part| part == b"private:child");
                        private += usize::from(is_private);
                        let marks = slot.windows(3).rev().find(|part| matches!(part, [164, 0, 1 | 2]));
                        assert_eq!(marks == Some(&[164, 0, 2]), is_private && closed, "{case}");
                    }
                    assert!(private == 0 || shields || !closed, "{case}");
                    cursor = i64::from_le_bytes(sent[..8].try_into().unwrap());
                }
            }
        }
        assert!(crate::free(id));
    }
}

#[test]
fn a_view_of_the_host_stands_inside_its_padding() {
    use super::{motion_tests::test_page, queries};
    let id = test_page(r#"state name = ""
        state tab = 0
        ZStack(alignment: .topLeading) { VStack(spacing: 0) {
            Media("video").padding(h: 20).frame(width: 200, height: 40)
            Segments(titles: ["A", "B"], binding: $tab).padding(h: 20).frame(width: 200, height: 40)
            Toggle(value: false).padding(h: 20).frame(width: 200, height: 40)
            TextField("Name", text: $name).padding(h: 20).frame(width: 200, height: 40)
        } }.fillWidth().fillHeight()"#);
    let kinds = [Kind::Media, Kind::Segments, Kind::Toggle, Kind::TextField];
    for (row, kind) in kinds.into_iter().enumerate() {
        let sent = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&[Input::Int(kind as i64)]), Input::Int(0), Input::Bool(true)]).unwrap();
        assert_eq!(sent[8..12], 1u32.to_le_bytes(), "{kind:?}");
        let place = [20., 40. * row as f64, 160., 40.].map(f64::to_le_bytes).concat();
        assert!(sent.windows(32).any(|bytes| bytes == place), "{kind:?}");
    }
    assert!(crate::free(id));
}

#[test]
fn a_page_that_hosts_its_fields_sends_them_like_media() {
    use super::{Output, PageHandle, find, motion_tests::test_page, perform, queries};
    for (view, is_secret) in [(r#"Media("m")"#, false), (r#"TextField("Note").rich(["entities": []])"#, false), (r#"TextField("Note").secretField("auth.password")"#, true)] {
        let id = test_page(&format!(r#"ZStack(alignment: .topLeading) {{
            ScrollView {{ {view}.frame(width: 80, height: 90) }}.frame(width: 80, height: 40).margin(leading: 20, top: 30)
        }}.fillWidth().fillHeight()"#));
        for hosts in [false, true, false] {
            let handle = find::<PageHandle>(id).unwrap();
            {
                let mut guard = handle.lock().unwrap();
                let live = guard.as_mut().unwrap();
                let mut surface = live.surface;
                surface.fields.hosts_text_fields = hosts;
                perform(live, surface, &[], &[], Output::Advance).unwrap();
            }
            let sent = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&[Input::Int(Kind::Media as i64)]), Input::Int(0), Input::Bool(false)]).unwrap();
            let is_mounted = hosts || view.starts_with("Media");
            assert_eq!(sent[8..12], u32::from(!is_secret || hosts).to_le_bytes(), "{view} {hosts}");
            assert_eq!(sent.len() > 33, is_mounted, "{view} {hosts}");
            if !is_mounted { continue }
            assert_eq!(sent[45..77], [20f64, 30., 80., 90.].map(f64::to_le_bytes).concat(), "{view}");
            let window = [20f64, 30., 80., 40.].map(f64::to_le_bytes).concat();
            assert_eq!(sent[77..].windows(32).filter(|part| *part == window).count(), 1, "{view}");
        }
        assert!(crate::free(id));
    }
}

#[test]
fn a_hosted_field_in_a_protected_place_is_not_sent() {
    use super::{Output, PageHandle, find, motion_tests::test_page, perform, queries};
    let named = r#"TextField("Note").secretField("auth.word")"#;
    for (view, given) in [
        (named.to_owned(), 1u32),
        (format!("{named}.preventsCapture()"), 0),
        (format!("VStack {{ {named} }}.preventsCapture()"), 0),
        (r#"TextField("Note").preventsCapture()"#.to_owned(), 0),
        (r#"VStack { TextField("Note") }.preventsCapture()"#.to_owned(), 0),
    ] {
        let id = test_page(&format!("VStack {{ {view}.frame(width: 80, height: 40) }}"));
        {
            let handle = find::<PageHandle>(id).unwrap();
            let mut guard = handle.lock().unwrap();
            let live = guard.as_mut().unwrap();
            let mut surface = live.surface;
            surface.fields.hosts_text_fields = true;
            perform(live, surface, &[], &[], Output::Advance).unwrap();
        }
        let sent = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&[Input::Int(Kind::Media as i64)]), Input::Int(0), Input::Bool(false)]).unwrap();
        assert_eq!(sent[8..12], given.to_le_bytes(), "{view}");
        assert!(crate::free(id));
    }
}

#[test]
fn a_secret_field_is_never_asked_of_the_host() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let id = test_page(r#"state closed = false
        state name = "Work"
        VStack {
            TextField(text: $name).preventsCapture(closed).frame(width: 90, height: 24)
            TextField("Password").secretField("auth.password").frame(width: 90, height: 24)
        }"#);
    let kinds = [Input::Int(Kind::TextField as i64)];
    for (closed, given) in [(false, 1u32), (true, 0), (false, 1)] {
        assert_eq!(step(id, Some(&packet(Some(closed), None)), Output::Advance).state, crate::DONE);
        let sent = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(0), Input::Bool(true)]).unwrap();
        assert_eq!(sent[8..12], given.to_le_bytes(), "{closed}");
    }
    assert!(crate::free(id));
}

#[test]
fn hosted_controls_stay_mounted_while_an_ancestor_is_busy() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let kinds = [Input::Int(Kind::Media as i64), Input::Int(Kind::TextField as i64)];
    let id = test_page(r#"state active = false
        state name = "Work"
        VStack {
            Media("folder").frame(width: 60, height: 60)
            TextField(text: $name).frame(width: 90, height: 24)
        }.busy(active)"#);
    let mut frames = Vec::new();
    for busy in [false, true, false] {
        assert_eq!(step(id, Some(&packet(Some(busy), None)), Output::Advance).state, crate::DONE);
        let native = queries::query(id, &[Input::Text("native"), Input::List(&[Input::Int(Kind::Media as i64)])]);
        assert_eq!(native, Some(vec![3]));
        let slots = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(0), Input::Bool(true), Input::List(&[])]).unwrap();
        assert_eq!(slots[8..12], 2u32.to_le_bytes(), "busy {busy}");
        let mut at = 16;
        for _ in 0..2 {
            let size = u32::from_le_bytes(slots[at..at + 4].try_into().unwrap()) as usize;
            let record = &slots[at + 4..at + 4 + size];
            assert_eq!(record[65] & 16 != 0, busy);
            frames.push(record[25..57].to_vec());
            at += 4 + size;
        }
    }
    assert_eq!(frames[..2], frames[2..4]);
    assert_eq!(frames[..2], frames[4..]);
}

#[test]
fn a_view_in_a_matched_card_is_placed_and_flies_with_the_card() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let kinds = Input::List(&[Input::Int(Kind::Media as i64)]);
    let flight = r#".matchedGeometry("card").animation(duration: 1, curve: "linear").margin(leading: on ? 60 : 10, top: on ? 120 : 20)"#;
    let twins = r#"Rect().fill("blue").frame(width: 100, height: 40).id("twin"); Media("panel").frame(width: 100, height: 40)"#;
    for (native, card) in [
        (1, format!("ZStack(alignment: .topLeading) {{ {twins} }}.frame(width: on ? 160 : 120, height: on ? 80 : 60){flight}")),
        (3, format!(r#"ZStack(alignment: .topLeading) {{ Rect().fill("blue").frame(width: 100, height: 40).id("twin") }}.matchedGeometry("twin").animation(duration: 1, curve: "linear").margin(leading: on ? 60 : 10, top: on ? 120 : 20); Media("panel").frame(width: 100, height: 40){flight}"#)),
    ] {
        let id = test_page(&format!("state moved = false\nZStack(alignment: .topLeading) {{ for on in [moved] key on {{ {card} }} }}.fillWidth().fillHeight()"));
        let place = || {
            let [controls, page] = [true, false].map(|controls| {
                let slots = queries::query(id, &[Input::Text("mediaSlots"), kinds, Input::Int(0), Input::Bool(controls)]).unwrap();
                assert_eq!(slots[8..12], 1u32.to_le_bytes(), "{card}");
                [45, 53, 61, 69].map(|at| f64::from_le_bytes(slots[at..at + 8].try_into().unwrap()))
            });
            if native == 1 { assert_eq!(page, controls, "{card}"); }
            controls
        };
        assert_eq!(place(), [10., 20., 100., 40.]);
        assert_eq!(step(id, Some(&packet(Some(true), None)), Output::Advance).state, crate::DONE);
        for (time, [x, y]) in [(0., [10., 20.]), (0.25, [22.5, 45.]), (0.5, [35., 70.]), (1.5, [60., 120.])] {
            let bytes = [b"LPI0".as_slice(), &f64::to_le_bytes(time)].concat();
            assert_eq!(step(id, Some(&bytes), Output::Advance).state, crate::DONE);
            assert_eq!(place(), [x, y, 100., 40.], "{card} at {time}");
            assert_corners_near(project_corners(place(), Matrix::IDENTITY), drawn_twin_corners(id), &format!("{card} at {time}"));
        }
        assert_eq!(queries::query(id, &[Input::Text("native"), kinds]), Some(vec![native]));
        assert!(crate::free(id));
    }
}

#[test]
fn a_view_that_cannot_be_shown_leaves_the_others_on_the_page() {
    use super::{motion_tests::test_page, queries};
    let kinds = Input::List(&[Input::Int(Kind::Media as i64)]);
    let id = test_page(r#"VStack { ZStack { Media("turned") }.rotation3D(x: 20); Media("plain").frame(width: 50, height: 40) }"#);
    let slots = queries::query(id, &[Input::Text("mediaSlots"), kinds, Input::Int(0), Input::Bool(false)]).unwrap();
    assert_eq!(slots[8..12], 1u32.to_le_bytes());
    assert!(crate::free(id));
}

#[cfg(test)]
fn project_corners(frame: [f64; 4], m: Matrix) -> [[f64; 2]; 4] {
    let [x, y, w, h] = frame;
    let m = m.0;
    [[x, y], [x + w, y], [x, y + h], [x + w, y + h]].map(|[px, py]| {
        let pw = px * m[3] + py * m[7] + m[15];
        [(px * m[0] + py * m[4] + m[12]) / pw, (px * m[1] + py * m[5] + m[13]) / pw]
    })
}

#[cfg(test)]
fn drawn_twin_corners(id: u64) -> [[f64; 2]; 4] {
    use loom_runtime::display::{Effect, Step};
    super::with_page_snapshot(id, |s| {
        let scene = s.display.drawing().unwrap();
        let mut stack: Vec<(usize, Matrix)> = Vec::new();
        for (i, cmd) in scene.commands.iter().enumerate() {
            while stack.last().is_some_and(|&(end, _)| i >= end) { stack.pop(); }
            match cmd.step {
                Step::Group { effect: Effect::Transform(t), end } => stack.push((
                    end as usize,
                    Matrix([t.a, t.b, 0., 0., t.c, t.d, 0., 0., 0., 0., 1., 0., t.tx, t.ty, 0., 1.]),
                )),
                Step::Group { effect: Effect::Project { matrix, anchor: [ax, ay] }, end } => {
                    let m = scene.matrices[matrix as usize];
                    stack.push((end as usize, m.translated(-ax, -ay, 0.).concat(Matrix::IDENTITY.translated(ax, ay, 0.))));
                }
                Step::Fill { shell, .. } if s.layout.id(s.session, cmd.element) == "twin" => {
                    let total = stack.iter().rev().fold(Matrix::IDENTITY, |acc, &(_, m)| acc.concat(m));
                    let f = shell.frame;
                    return project_corners([f.x, f.y, f.width, f.height], total);
                }
                _ => {}
            }
        }
        panic!("twin not drawn");
    }).unwrap()
}

#[cfg(test)]
fn slot_probe_corners(id: u64) -> ([[f64; 2]; 4], u8) {
    let packet = super::queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
    assert_eq!(u32::from_le_bytes(packet[..4].try_into().unwrap()), 1);
    let f = |at: usize| f64::from_le_bytes(packet[at..at + 8].try_into().unwrap());
    let frame = [f(25), f(33), f(41), f(49)];
    let flags = packet[65];
    let matrix = if flags & 32 != 0 {
        Matrix(std::array::from_fn(|i| f(74 + i * 8)))
    } else if flags & 4 != 0 {
        let [x, y, width, height] = [74, 82, 90, 98].map(f);
        Matrix([width, 0., 0., 0., 0., height, 0., 0., 0., 0., 1., 0., x, y, 0., 1.])
    } else {
        Matrix::IDENTITY
    };
    (project_corners(frame, matrix), flags)
}

#[cfg(test)]
fn assert_corners_near(got: [[f64; 2]; 4], want: [[f64; 2]; 4], label: &str) {
    for (g, w) in got.iter().zip(&want) {
        assert!((g[0] - w[0]).abs() < 1e-6 && (g[1] - w[1]).abs() < 1e-6, "{label}: got {got:?} want {want:?}");
    }
}

#[cfg(test)]
fn pointer_at(id: u64, time: f64, point: Option<[f64; 2]>) {
    use loom_runtime::controls::{Point, actions::Tap, batch::{Input as Control, TimedInput}};
    let handle = super::find::<super::PageHandle>(id).unwrap();
    let mut guard = handle.lock().unwrap();
    let live = guard.as_mut().unwrap();
    live.surface.now = time;
    let event = match point {
        Some([x, y]) => Control::Hover { point: Point { x, y }, leave_local: None, content_changed: false },
        None => Control::LeaveLook,
    };
    live.page.step_inputs(&[], &[TimedInput { time, event }], live.surface, &mut live.metrics, |_, _, _| Tap::default()).unwrap();
    super::perform(live, live.surface, &[], &[], super::Output::Advance).unwrap();
}

#[cfg(test)]
fn max_corner_shift(a: [[f64; 2]; 4], b: [[f64; 2]; 4]) -> f64 {
    a.iter().zip(&b).fold(0_f64, |best, (p, q)| best.max((p[0] - q[0]).hypot(p[1] - q[1])))
}

#[test]
fn static_turns_of_a_media_slot_match_the_drawn_corners() {
    use super::{Output, motion_tests::test_page, step};
    for modifier in [
        ".scale(x: 0.5, y: 1.5)",
        ".scale(x: -1, y: 0.5)",
        ".scale(x: 0.75, y: 1.5).anchor(.topLeading)",
        ".rotation(30).anchor(.bottomTrailing)",
        ".scale(0.75).rotation(90)",
    ] {
        let id = test_page(&format!(r#"ZStack(alignment: .topLeading) {{
            ZStack(alignment: .topLeading) {{
                Rect().fill("blue").frame(width: 40, height: 24).id("twin")
                Media("probe").frame(width: 40, height: 24)
            }}.frame(width: 100, height: 80){modifier}
        }}.frame(width: 240, height: 200)"#));
        let bytes = [b"LPI0".as_slice(), &1_f64.to_le_bytes()].concat();
        assert_eq!(step(id, Some(&bytes), Output::Advance).state, crate::DONE);
        let (slot, flags) = slot_probe_corners(id);
        assert_eq!(flags & 33, 32, "{modifier}");
        let drawn = super::with_page_snapshot(id, |s| s.display.drawing().unwrap().commands.iter().any(|cmd| {
            s.layout.id(s.session, cmd.element) == "twin"
        })).unwrap();
        assert!(drawn, "{modifier}");
        assert_corners_near(slot, drawn_twin_corners(id), modifier);
        assert!(crate::free(id));
    }
}

#[test]
fn a_hosted_media_slot_matches_the_drawn_twin_under_pointer_tilt() {
    use super::{Output, motion_tests::{schedule, test_page}, step};
    let id = test_page(r#"ZStack(alignment: .topLeading) {
        ZStack(alignment: .topLeading) {
            ZStack { Rect().fill("blue").frame(width: 30, height: 20).id("twin") }.frame(width: 30, height: 20)
                .offset(x: 40, y: 30).pointerTransform(reference: "card", parallaxX: 4, parallaxY: 4, returnSpring: 0.2)
            ZStack { Media("probe").frame(width: 30, height: 20) }.frame(width: 30, height: 20)
                .offset(x: 40, y: 30).pointerTransform(reference: "card", parallaxX: 4, parallaxY: 4, returnSpring: 0.2)
        }.frame(width: 200, height: 120)
            .pointerTransform(reference: "card", pitch: 6.5, yaw: 6.5, perspective: 800, origin: [0, 0], returnSpring: 0.2)
            .transform(matrix: [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -0.0005, 0, 0, 0, 1]).id("face")
    }.frame(width: 200, height: 120).id("card")"#);
    let advance = |time: f64| {
        let bytes = [b"LPI0".as_slice(), &time.to_le_bytes()].concat();
        assert_eq!(step(id, Some(&bytes), Output::Advance).state, crate::DONE);
    };
    advance(1.0);
    let (rest, rest_flags) = slot_probe_corners(id);
    assert_eq!(rest_flags & 1, 0);
    assert!(!schedule(id).0);
    assert_corners_near(rest, drawn_twin_corners(id), "rest");
    pointer_at(id, 1.0, Some([180., 10.]));
    let mut peak = 0_f64;
    for frame in 1..=30 {
        advance(1.0 + f64::from(frame) / 60.);
        let (slot, flags) = slot_probe_corners(id);
        assert_eq!(flags & 1, 0);
        assert_corners_near(slot, drawn_twin_corners(id), &format!("tilt frame={frame}"));
        peak = peak.max(max_corner_shift(slot, rest));
    }
    assert!(peak > 2., "peak shift was {peak}");
    pointer_at(id, 1.6, None);
    for frame in 1..=90 {
        advance(1.6 + f64::from(frame) / 60.);
        let (slot, flags) = slot_probe_corners(id);
        assert_eq!(flags & 1, 0);
        assert_corners_near(slot, drawn_twin_corners(id), &format!("return frame={frame}"));
    }
    assert!(!schedule(id).0);
    assert_corners_near(slot_probe_corners(id).0, rest, "settled");
    assert!(crate::free(id));
}

#[test]
fn a_hosted_media_slot_matches_fit_thickness_shift_rotate_raw_and_roll() {
    use super::{Output, motion_tests::{schedule, test_page}, queries, step};
    let id = test_page(r#"ZStack(alignment: .topLeading) {
        ZStack(alignment: .topLeading) {
            Rect().fill("blue").frame(width: 40, height: 24).id("twin")
            Media("probe").frame(width: 40, height: 24)
        }.frame(width: 160, height: 100)
            .pointerTransform(reference: "card", pitch: 14, yaw: 18, perspective: 300, fit: true, thickness: 12, shift: true, parallaxX: 5, parallaxY: -3, rotate: 12, raw: true, returnSpring: 0).id("face")
    }.frame(width: 160, height: 100).id("card")"#);
    let advance = |time: f64| {
        let bytes = [b"LPI0".as_slice(), &time.to_le_bytes()].concat();
        assert_eq!(step(id, Some(&bytes), Output::Advance).state, crate::DONE);
    };
    advance(1.0);
    let (rest, rest_flags) = slot_probe_corners(id);
    assert_eq!(rest_flags & 33, 0);
    assert!(!schedule(id).0);
    assert_corners_near(rest, drawn_twin_corners(id), "rest");
    assert_eq!(queries::query(id, &[Input::Text("pointerTransform"), Input::Text("roll"), Input::Text("card"), Input::Double(0.25)]), Some(vec![3]));
    pointer_at(id, 1.0, Some([140., 15.]));
    let mut peak = 0_f64;
    for frame in 1..=30 {
        advance(1.0 + f64::from(frame) / 60.);
        let (slot, flags) = slot_probe_corners(id);
        assert_eq!(flags & 1, 0);
        assert_corners_near(slot, drawn_twin_corners(id), &format!("rich frame={frame}"));
        peak = peak.max(max_corner_shift(slot, rest));
    }
    assert!(peak > 2., "rich peak shift was {peak}");
    assert_eq!(queries::query(id, &[Input::Text("pointerTransform"), Input::Text("roll"), Input::Text("card"), Input::Double(0.)]), Some(vec![3]));
    pointer_at(id, 1.6, None);
    for frame in 1..=90 {
        advance(1.6 + f64::from(frame) / 60.);
        let (slot, flags) = slot_probe_corners(id);
        assert_eq!(flags & 1, 0);
        assert_corners_near(slot, drawn_twin_corners(id), &format!("rich return frame={frame}"));
    }
    let (settled, settled_flags) = slot_probe_corners(id);
    assert_eq!(settled_flags & 33, 0);
    assert!(!schedule(id).0);
    assert_corners_near(settled, rest, "rich settled");
    assert!(crate::free(id));
}

#[test]
fn a_motion_that_a_layer_plays_leaves_the_slot_where_the_layout_puts_it() {
    use super::{host, motion_tests::{change, hosted, test_document, test_page}, queries};
    let media = r#"Media("m").frame(width: 50, height: 40)"#;
    let seconds = r#"animation(duration: 0.4, curve: "linear")"#;
    for (content, start) in [
        (format!(r#"if on {{ {media}.transition("grow@0.2/0.4/linear") }}"#), [0., 0., 50., 40.]),
        (format!(r#"if on {{ {media}.transition("slideBottom/0.4/linear") }}"#), [0., 0., 50., 40.]),
        (format!(r#"if on {{ ZStack {{ {media} }}.transition("grow@0.2/0.4/linear") }}"#), [0., 0., 50., 40.]),
        (format!("{media}.margin(leading: on ? 80 : 0).{seconds}"), [80., 0., 50., 40.]),
        (format!("{media}.offset(x: on ? 80 : 0).{seconds}"), [0., 0., 50., 40.]),
        (format!(r#"if on {{ {media}.margin(leading: 80).matchedGeometry("m").{seconds} }} else {{ {media}.matchedGeometry("m").{seconds} }}"#), [80., 0., 50., 40.]),
    ] {
        let source = format!("state on = false\nZStack(alignment: .topLeading) {{ {content} }}.fillWidth().fillHeight()");
        let pages = [test_page(&source), hosted(host::tests::hosted_document(&test_document(&source), 1))];
        for page in pages { change(page, 0.5, false); }
        for time in [1., 1.2, 1.5] {
            let [drawn, layered] = pages.map(|page| {
                change(page, time, true);
                let bytes = queries::query(page, &[Input::Text("mediaSlots")]).unwrap();
                [25, 33, 41, 49].map(|i| f64::from_le_bytes(bytes[i..i + 8].try_into().unwrap()))
            });
            if time == 1. { assert_eq!(drawn, start, "{content}"); }
            for (a, b) in drawn.into_iter().zip(layered) { assert!((a - b).abs() < 0.001, "{content} at {time}: {drawn:?} {layered:?}"); }
        }
        for page in pages { assert!(crate::free(page)); }
    }
}

#[cfg(test)]
pub(crate) type Track = (u8, [f64; 5], Vec<Vec<f64>>);

#[cfg(test)]
fn slot_tracks(id: u64) -> Vec<Track> {
    tracks_in(&super::queries::query(id, &[Input::Text("mediaSlots")]).unwrap())
}

#[cfg(test)]
fn tracks_in(packet: &[u8]) -> Vec<Track> {
    let float = |at: usize| f64::from_le_bytes(packet[at..at + 8].try_into().unwrap());
    let count = |at: usize| u32::from_le_bytes(packet[at..at + 4].try_into().unwrap()) as usize;
    let clips = 70 + count(66) * 4;
    let (mut at, mut found) = (clips + 4, Vec::new());
    for _ in 0..count(clips) {
        if packet[at] < 6 { break }
        let (rows, width) = (count(at + 41), count(at + 45) + 1);
        let row = |i: usize| (0..width).map(|j| float(at + 49 + (i * width + j) * 8)).collect();
        found.push((packet[at], std::array::from_fn(|i| float(at + 1 + i * 8)), (0..rows).map(row).collect()));
        at += 49 + rows * width * 8;
    }
    found
}

#[cfg(test)]
fn tracks_at(packet: &[u8], mut at: usize) -> (Vec<Track>, usize) {
    let float = |at: usize| f64::from_le_bytes(packet[at..at + 8].try_into().unwrap());
    let count = |at: usize| u32::from_le_bytes(packet[at..at + 4].try_into().unwrap()) as usize;
    let tracks = count(at);
    at += 4;
    let found = (0..tracks).map(|_| {
        let (rows, width) = (count(at + 41), count(at + 45) + 1);
        let row = |i: usize| (0..width).map(|j| float(at + 49 + (i * width + j) * 8)).collect();
        let track = (packet[at], std::array::from_fn(|i| float(at + 1 + i * 8)), (0..rows).map(row).collect());
        at += 49 + rows * width * 8;
        track
    }).collect();
    (found, at)
}

#[cfg(test)]
fn moment(rows: &[Vec<f64>], progress: f64) -> Vec<f64> {
    let after = rows.iter().position(|row| row[0] >= progress).unwrap().max(1);
    let (a, b) = (&rows[after - 1], &rows[after]);
    let by = (progress - a[0]) / (b[0] - a[0]);
    a[1..].iter().zip(&b[1..]).map(|(a, b)| a + (b - a) * by).collect()
}

#[cfg(test)]
fn rest_frame(corners: [[f64; 2]; 4]) -> [f64; 4] {
    let [a, _, _, d] = corners;
    [a[0], a[1], d[0] - a[0], d[1] - a[1]]
}

#[test]
fn a_repeating_fade_belongs_to_the_media_itself_and_not_to_its_ancestor() {
    use super::{host, motion_tests::{change, hosted, test_document}};
    let keys = r#".keyframes(opacity: on ? [1, 0.2] : [], duration: 2, repeat: 1000, autoreverse: true, curve: "linear")"#;
    for own in [false, true] {
        let media = r#"Media("a").frame(width: 50, height: 50)"#;
        let source = format!("state on = false\nVStack {{ {media}{} }}{}", if own { keys } else { "" }, if own { "" } else { keys });
        let id = hosted(host::tests::hosted_document(&test_document(&source), 1));
        change(id, 0.5, false);
        change(id, 1., true);
        let tracks = slot_tracks(id);
        if own {
            let [(9, span, rows)] = &tracks[..] else { panic!("tracks: {}", tracks.len()) };
            assert_eq!(*span, [1., 2., 1., 1000., 0.]);
            assert_eq!(rows, &[vec![0., 1.], vec![1., 0.2]]);
        } else {
            assert!(tracks.is_empty());
        }
        change(id, 1.1, false);
        assert!(slot_tracks(id).is_empty());
        assert!(crate::free(id));
    }
}

#[test]
fn a_linear_fade_keeps_its_keys_and_absolute_clock_on_a_hosted_slot() {
    use super::{host, motion_tests::{change, hosted, test_document}};
    let source = r#"state on = false
        VStack(spacing: 0) {
            Media("a").frame(width: 50, height: 50).opacity(0.5)
        }.keyframes(opacity: on ? [0, 0.6, 1] : [], times: [0, 0.25, 1],
            duration: 0.4, since: on ? 1 : 0, curve: "linear")"#;
    let id = hosted(host::tests::hosted_document(&test_document(source), 1));
    change(id, 0.5, false);
    change(id, 1., true);
    let tracks = slot_tracks(id);
    let [(9, span, rows)] = &tracks[..] else { panic!("tracks: {}", tracks.len()) };
    assert_eq!(*span, [1., 0.4, 0., 1., 1.]);
    assert_eq!(rows, &[vec![0., 0.], vec![0.25, 0.3], vec![1., 0.5]]);
    change(id, 1.5, true);
    assert!(slot_tracks(id).is_empty());
    assert!(crate::free(id));
}

#[cfg(test)]
fn moving_tracks(id: u64, held: &mut (i64, std::collections::BTreeMap<u64, Vec<Track>>)) {
    tracks_of(id, "movingMedia", held);
}

#[cfg(test)]
fn tracks_of(id: u64, mode: &str, held: &mut (i64, std::collections::BTreeMap<u64, Vec<Track>>)) {
    let kinds = [Input::Int(Kind::Media as i64)];
    let packet = super::queries::query(id, &[Input::Text(mode), Input::List(&kinds), Input::Int(held.0), Input::Bool(false), Input::List(&[])]).unwrap();
    let count = |at: usize| u32::from_le_bytes(packet[at..at + 4].try_into().unwrap()) as usize;
    let long = |at: usize| u64::from_le_bytes(packet[at..at + 8].try_into().unwrap());
    let removed = Some(count(12)).filter(|&n| n != u32::MAX as usize).unwrap_or(0);
    let mut at = 16 + removed * 8;
    (0..removed).for_each(|i| { held.1.remove(&long(16 + i * 8)); });
    for _ in 0..count(8) {
        held.1.insert(long(at + 9), tracks_in(&packet[at + 4..]));
        at += 4 + count(at);
    }
    held.0 = long(0) as i64;
}

#[test]
fn a_moving_hosted_view_is_computed_again_only_when_its_motion_changes() {
    use super::{Output, Scroll, host, motion_tests::{change, hosted, test_document}, perform};
    let beside = r#"Text(on ? "b" : "a"); if on { Media("b").frame(width: 9, height: 9) }; Rect().frame(width: 9, height: on ? 9 : 5).opacity(on ? 1 : 0.5)"#;
    let grows = r#".keyframes(scale: [1, 1, 2], times: [0, 0.5, 1], duration: 60)"#;
    let [plain, fades] = ["", "opacity: [1, 0.2], "].map(|own| format!(".keyframes({own}x: [0, 9], duration: 60)"));
    let (plain, fades, lowers) = (&*plain, &*fades, &*format!("{fades}.margin(top: on ? 20 : 0)"));
    for (own, row, list, beside, by, again) in [
        (fades, "", "", beside, 0., 0),
        (fades, "", "", "", 20., 0),
        (fades, ".frame(height: on ? 90 : 80)", "", "", 0., 0),
        (plain, ".opacity(on ? 1 : 0.5)", "", "", 0., 0),
        (fades, ".opacity(on ? 1 : 0.5)", "", "", 0., 2),
        (fades, ".offset(x: on ? 9 : 0)", "", "", 0., 2),
        (fades, ".scale(on ? 1 : 0.5)", "", "", 0., 2),
        (fades, ".keyframes(x: on ? [40, 0] : [], duration: 9)", "", "", 0., 2),
        (fades, ".keyframes(x: on ? [40, 0] : [30, 0], duration: 60)", "", "", 0., 2),
        (fades, &format!(r#"{grows}.anchor(on ? "top" : "bottom")"#), "", "", 0., 2),
        (fades, &format!(".frame(height: on ? 90 : 80){grows}"), "", "", 0., 2),
        (fades, "", ".offset(x: 9)", "", 20., 0),
        (fades, "", ".scale(0.5)", "", 20., 0),
        (fades, "", ".opacity(0.5)", "", 20., 0),
        (fades, "", ".scale(on ? 1 : 0.5)", "", 20., 2),
        (fades, "", ".rotation(9)", "", 20., 0),
        (fades, "", ".transform(matrix: [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -0.0005, 0, 0, 0, 1])", "", 20., 2),
        (fades, r#".keyframes(matrix: [[1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1], [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 9, 0, 0, 1]], duration: on ? 60 : 30)"#, "", "", 0., 2),
        (lowers, ".keyframes(matrix: [[1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1], [2, 0, 0, 0, 0, 2, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]], duration: 60)", "", "", 0., 2),
        (fades, "", grows, "", 20., 2),
        (fades, "", grows, beside, 0., 0),
    ] {
        let source = format!(r#"state on = false
            VStack {{ {beside}
            ScrollView {{ List(spacing: 0) {{ for i in range(2) key i {{
                VStack {{ Media("a").frame(width: 50, height: 50){own} }}{row}
            }}
            Rect().frame(width: 9, height: 900) }} }}.frame(width: 100, height: 100).id("list"){list} }}"#);
        let id = hosted(host::tests::hosted_document(&test_document(&source), 1));
        let mut held = Default::default();
        for time in [0.5, 1.] {
            change(id, time, false);
            moving_tracks(id, &mut held);
        }
        let before = HANDED.get();
        change(id, 1.5, true);
        crate::find::<super::PageHandle>(id).unwrap().lock().unwrap().as_mut().map(|live| {
            let instance = live.page.named_instance("list").unwrap();
            perform(live, live.surface, &[], &[Scroll { instance, distance: by }], Output::Advance).unwrap();
            let layout = live.page.snapshot().unwrap().layout;
            assert_eq!(layout.layout.tree.offset(layout.element(instance as usize).unwrap()).y, by);
        });
        moving_tracks(id, &mut held);
        assert_eq!((HANDED.get() - before, held.1.len()), (again, 2), "{row} {list} {beside} {by}");
        let mut fresh = Default::default();
        moving_tracks(id, &mut fresh);
        let [held_counts, fresh_counts] = [&held, &fresh].map(|all| all.1.iter().map(|(id, tracks)| (*id, tracks.len())).collect::<Vec<_>>());
        assert_eq!(held_counts, fresh_counts, "{row} {list} {beside} {by}");
        for (held, fresh) in held.1.values().flatten().zip(fresh.1.values().flatten()) {
            assert_eq!((held.0, held.1, held.2.len()), (fresh.0, fresh.1, fresh.2.len()), "{row} {list} {beside} {by}");
            for (a, b) in held.2.iter().flatten().zip(fresh.2.iter().flatten()) { assert!((a - b).abs() < 1e-6, "{row} {list} {beside} {by}: {a} {b}"); }
        }
        assert!(crate::free(id));
    }
}

#[cfg(test)]
fn rows_with_media(own: &str) -> super::state_tests::PointerPage {
    let page = super::state_tests::PointerPage::at_size(&format!(r#"ScrollView {{ List(spacing: 0) {{ for row in ["a", "b", "c"] key row {{
        HStack {{ Media(row).frame(width: 50, height: 50){own}; Rect().fill(.accent).frame(width: 50, height: 50) }}.frame(height: 60).fillWidth().id(row)
    }}.rowHeight(60).onMove {{}} }} }}.fillWidth().fillHeight()"#), 0, [300, 180], 1., (1 << 24) | (1 << 25));
    super::motion_tests::hosted(page.0);
    super::motion_tests::resources_changed(page.0);
    page
}

#[cfg(test)]
fn shown_ways(page: u64, times: &[f64]) -> Vec<Vec<[f64; 4]>> {
    let mut held = Default::default();
    tracks_of(page, "mediaSlots", &mut held);
    let moving = held.1.into_values().filter(|tracks| !tracks.is_empty());
    moving.map(|tracks| times.iter().map(|&time| pose_of(&tracks, time)).collect()).collect()
}

#[cfg(test)]
fn painted_row_way(page: u64, times: &[f64]) -> Vec<f64> {
    crate::with_page_snapshot(page, |s| {
        let scene = s.display.drawing().unwrap();
        let ways: Vec<Vec<f64>> = scene.commands.iter().enumerate().filter_map(|(at, command)| {
            let (track, _) = scene.loop_at(at).filter(|_| s.layout.layout.tree.n(command.element).kind == Kind::HStack)?;
            let rows = track.rows(LoopPart::Turn);
            let first = rows.iter().position(|row| row[..2] == [7., 6.])?;
            let keys: Vec<_> = rows[first + 1..].iter().take_while(|row| row[0] == 8.).map(|row| vec![row[1], row[2]]).collect();
            Some(times.iter().map(|time| moment(&keys, ((time - rows[first][3]) / rows[first][4]).clamp(0., 1.))[0]).collect())
        }).collect();
        let [way] = &ways[..] else { panic!("{ways:?}") };
        way.clone()
    }).unwrap()
}

#[test]
fn a_hosted_view_rides_with_its_row_to_the_new_place() {
    use super::state_tests::int;
    for (turned, wide) in [("", 1.), (".scaleX(-1)", -1.)] {
        let page = rows_with_media(turned);
        let rides = |start: f64, from: f64| {
            let times = [0., 0.03, 0.08, 0.125, 0.18, 0.22, 0.25, 0.4].map(|after| start + after);
            let ways = shown_ways(page.0, &times);
            let [way] = &ways[..] else { panic!("{} views move{turned}", ways.len()) };
            let rest = way[7];
            assert_eq!([way[0][0], way[0][1] - rest[1], way[0][2] - rest[2]], [wide, 0., from]);
            for (shown, painted) in way.iter().zip(painted_row_way(page.0, &times)) {
                assert!((shown[2] - rest[2] - painted).abs() < 0.1, "{shown:?} and {painted}{turned}");
            }
        };
        assert!(shown_ways(page.0, &[2.]).is_empty());
        page.send_at(0, [150., 30.], &[int(1)], 2.);
        page.send_at(6, [150., 100.], &[int(3)], 2.1);
        rides(2.1, 60.);
        super::advance_display(page.0, 2.5);
        page.send_at(1, [150., 100.], &[vec![0], vec![1]], 2.6);
        rides(2.6, 10.);
        super::advance_display(page.0, 3.);
        assert!(shown_ways(page.0, &[3.]).is_empty());
    }
}

#[test]
fn a_hosted_view_rides_with_its_row_and_keeps_its_own_motion() {
    use super::state_tests::int;
    for (own, x, opacity) in [("x: [0, 40]", 1., [1., 1.]), ("opacity: [0, 1]", 0., [0.11, 0.135])] {
        let page = rows_with_media(&format!(r#".keyframes({own}, duration: 10, curve: "linear")"#));
        page.send_at(0, [150., 30.], &[int(1)], 2.);
        page.send_at(6, [150., 100.], &[int(3)], 2.1);
        let ways = shown_ways(page.0, &[2.1, 2.35]);
        assert_eq!(ways.len(), 3);
        let rides: Vec<_> = ways.iter().filter(|way| way[0][2] != way[1][2]).collect();
        let [way] = rides[..] else { panic!("{ways:?}") };
        let close = |a: f64, b: f64| (a - b).abs() < 0.01;
        assert!(close(way[0][2] - way[1][2], 60.) && close(way[1][1] - way[0][1], x), "{way:?}");
        assert!(close(way[0][3], opacity[0]) && close(way[1][3], opacity[1]), "{way:?}");
    }
}

#[cfg(test)]
fn view_tops(page: u64, controls: bool) -> Vec<f64> {
    use loom_render::page_paint::PagePaint;
    use std::collections::BTreeMap;
    let (host, painted) = crate::with_page_snapshot(page, |s| {
        let instances = s.session.instances();
        let media = PagePaint::new(s.session).media_places(s.layout, s.display, true).unwrap();
        let tops: BTreeMap<_, _> = media.iter().map(|media| {
            let (frame, _) = PagePaint::media_geometry(s.layout, &media.layer).unwrap();
            (instances[media.layer.instance as usize].identity.0, media.transform.apply(frame.x, frame.y).1)
        }).collect();
        (Input::Int(instances[0].identity.0 as i64), tops)
    }).unwrap();
    let (mode, edge, next) = if controls { ("mediaUpdates", 9, 67) } else { ("mediaSlots", 13, 47) };
    let kinds = [Input::Int(Kind::Media as i64)];
    let ask = |since: u64, presented: &[Input<'_>]| {
        super::queries::query(page, &[Input::Text(mode), Input::List(&kinds), Input::Int(since as i64), Input::Bool(controls), Input::List(presented)]).unwrap()
    };
    let sent = || {
        let handle = super::find::<super::PageHandle>(page).unwrap();
        let guard = handle.lock().unwrap();
        let media = &guard.as_ref().unwrap().media;
        (media.cursor, media.all().into_iter().collect::<BTreeMap<_, _>>())
    };
    ask(sent().0, &[]);
    let (_, changed) = sent();
    for presented in [&[host][..], &[]] {
        let packet = ask(0, presented);
        let long = |at: usize| u64::from_le_bytes(packet[at..at + 8].try_into().unwrap());
        let float = |at: usize| f64::from_bits(long(at));
        let (mut at, mut shown) = (16, BTreeMap::new());
        while at < packet.len() {
            let mut card = at + 82;
            while !controls && packet[card] == 6 { card += 49 + long(card + 41) as u32 as usize * (long(card + 45) as u32 as usize + 1) * 8; }
            let scroll = card + next;
            let around = scroll + next;
            assert_eq!([packet[card], packet[scroll], packet[around]], [0, 2, 0]);
            assert_eq!([scroll, around].map(|clip| float(clip + edge)), [20., 0.]);
            assert!(packet[at + 69] & 8 == 0 || long(at + 4) as u32 as usize == painted.len() - 1, "a held view is covered");
            let top = float(at + 37) + if controls { 20. } else { 0. };
            let [start, height] = [0, 16].map(|by| float(card + edge + by));
            assert!(start <= top && top + 50. <= start + height, "{top} is cut by {start} {height}");
            shown.insert(long(at + 9), top);
            at += 4 + long(at) as u32 as usize;
        }
        assert!(shown.keys().eq(painted.keys()) && shown.values().zip(painted.values()).all(|(a, b)| (a - b).abs() < 1e-6), "{shown:?} and {painted:?}");
    }
    assert_eq!(changed, sent().1);
    painted.into_values().map(f64::round).collect()
}

#[test]
fn a_view_stays_in_its_row_while_rows_change_places() {
    use super::state_tests::{PointerPage, int};
    let painted = ([[25., 85.], [72., 67.], [91., 44.], [95., 25.]], [88., 85.]);
    for (host, controls, (held, dropped)) in [(4096, true, painted), (0, false, painted), (1 << 25, false, ([[95., 25.]; 4], [85.; 2]))] {
        let page = PointerPage::at_size(r#"ZStack { ZStack {
            ScrollView { VStack { List(spacing: 0) { for row in ["a", "b", "c", "d"] key row {
                HStack { Media(row).frame(width: 50, height: 50) }.frame(height: 60).fillWidth()
            }.rowHeight(60).onMove {} } }.clip() }.fillWidth().fillHeight().margin(top: 20)
        }.fillWidth().fillHeight().clip() }.fillWidth().fillHeight()"#, 0, [300, 400], 1., (1 << 24) | host);
        if host == 1 << 25 {
            super::motion_tests::hosted(page.0);
            super::motion_tests::resources_changed(page.0);
        }
        let tops = || view_tops(page.0, controls);
        assert_eq!(tops(), [25., 85., 145., 205.]);
        page.send_at(0, [150., 50.], &[int(1)], 2.);
        for (time, [a, b]) in [2.1, 2.15, 2.2, 2.4].into_iter().zip(held) {
            page.send_at(6, [150., 120.], &[int(3)], time);
            assert_eq!(tops(), [a, b, 145., 205.], "{host} {time}");
        }
        page.send_at(1, [150., 120.], &[vec![0], vec![1]], 2.6);
        for (time, a) in [2.7, 3.].into_iter().zip(dropped) {
            page.send_at(6, [150., 120.], &[int(0)], time);
            assert_eq!(tops(), [a, 25., 145., 205.], "{host} {time}");
        }
        page.send_at(0, [150., 230.], &[int(1)], 4.);
        for time in [4.1, 4.4] { page.send_at(6, [150., 290.], &[int(3)], time); }
        assert_eq!(tops(), [85., 25., 145., 265.], "{host}");
    }
}

#[cfg(test)]
fn two_moving(row: &str, own: &str) -> u64 {
    use super::{host, motion_tests::{change, hosted, test_document}};
    let id = hosted(host::tests::hosted_document(&test_document(&format!(r#"state on = false
        ScrollView {{ List(spacing: 0) {{ for i in range(2) key i {{
            VStack {{ Media("a").frame(width: 50, height: 50).keyframes({own}, duration: 60) }}{row}
        }} }} }}.frame(width: 100, height: 100)"#)), 1));
    change(id, 0.5, false);
    id
}

#[test]
fn a_moving_hosted_view_follows_the_scroll_path_of_its_row() {
    let id = two_moving(".scrollPath(offset: 0, at: [0, 200], x: [0, 50])", "x: [0, 9]");
    let mut held = Default::default();
    for (offset, count) in [(Input::Null, 1), (Input::Double(9.), 0), (Input::Null, 1)] {
        super::queries::query(id, &[Input::Text("scrollPathPage"), offset]).unwrap();
        super::motion_tests::change(id, 0.5, false);
        moving_tracks(id, &mut held);
        assert_eq!(held.1.values().map(Vec::len).collect::<Vec<_>>(), [count; 2], "{offset:?}");
    }
    assert!(crate::free(id));
}

#[test]
fn a_hosted_view_that_grows_keeps_its_pivot_while_its_row_moves() {
    use super::motion_tests::change;
    let id = two_moving(r#".offset(x: on ? 90 : 0).animation(duration: 1, curve: "linear")"#, "scale: [1, 2]");
    let [mut still, mut held] = [(); 2].map(|()| Default::default());
    moving_tracks(id, &mut still);
    change(id, 1., true);
    change(id, 1.5, true);
    moving_tracks(id, &mut held);
    let ends = |held: &(i64, std::collections::BTreeMap<u64, Vec<Track>>)| held.1.values().map(|tracks| tracks[0].2.last().unwrap()[13]).collect::<Vec<_>>();
    assert_eq!((ends(&held), ends(&still)), (vec![0.; 2], vec![0.; 2]));
    assert!(crate::free(id));
}

#[test]
fn a_failed_answer_leaves_no_hosted_view_behind() {
    let id = two_moving("", "x: [0, 9]");
    let handle = crate::find::<super::PageHandle>(id).unwrap();
    let mut guard = handle.lock().unwrap();
    let live = guard.as_mut().unwrap();
    let mut changes = Changes::default();
    let kinds = [Input::Int(Kind::Media as i64)];
    let mut ask = |w: &mut Writer| changes.write(&mut live.page, 0.5, &kinds, 0, false, &[], false, &[], false, "movingMedia", None, w);
    let mut whole = Writer(Vec::new());
    ask(&mut whole).unwrap();
    let mut changes = Changes::default();
    let mut ask = |w: &mut Writer| changes.write(&mut live.page, 0.5, &kinds, 0, false, &[], false, &[], false, "movingMedia", None, w);
    assert!(ask(&mut Writer(vec![0; (32 << 20) - whole.0.len() + 1])).is_none());
    let mut again = Writer(Vec::new());
    ask(&mut again).unwrap();
    assert!(again.0 == whole.0, "{} {}", again.0.len(), whole.0.len());
    drop(guard);
    assert!(crate::free(id));
}

#[test]
fn a_hosted_run_keeps_only_the_samples_that_a_person_can_see() {
    use super::{host, motion_tests::{change, hosted, test_document}};
    let run = |keys: &str, seconds: f64, kind: u8, lazy: bool| {
        let row = format!(r#"VStack {{ Media("a").frame(width: 50, height: 50) }}.keyframes({keys}, duration: {seconds})"#);
        let source = format!("state on = false\n{}", if lazy { format!("ScrollView {{ List(spacing: 0) {{ for i in range(1) key i {{ {row} }} }} }}") } else { row });
        let id = hosted(host::tests::hosted_document(&test_document(&source), 1));
        change(id, 0.5, false);
        change(id, 1., true);
        let mut held = Default::default();
        moving_tracks(id, &mut held);
        let tracks = if lazy { held.1.into_values().next().unwrap() } else { slot_tracks(id) };
        assert!(crate::free(id));
        assert_eq!(tracks.iter().map(|track| track.0).collect::<Vec<_>>(), [kind], "{keys} {seconds}");
        tracks[0].2.clone()
    };
    for [a, b, c, d] in [[0., 0., 1., 1.], [0.87, 0., 0.13, 1.], [0.95, 0., 0.05, 1.], [0., 0.55, 0.45, 1.]] {
        for (seconds, lazy) in [1., 8., 60.].into_iter().flat_map(|seconds| [(seconds, false), (seconds, true)]) {
            let curve = format!("curve: [{a}, {b}, {c}, {d}]");
            let moved = run(&format!("x: on ? [0, 1000] : [], {curve}"), seconds, 6, lazy);
            let faded = run(&format!("opacity: on ? [1, 0] : [], {curve}"), seconds, 9, lazy);
            assert!(moved.len() < 300 && faded.len() < 300, "{seconds} {} {}", moved.len(), faded.len());
            let grid = (seconds * SAMPLES_A_SECOND).min(MOST_SAMPLES);
            for i in 0..=grid as usize {
                let at = i as f64 / grid;
                let rest = 1. - loom_motion::bezier([a, b, c, d], at);
                let (x, level) = (moment(&moved, at)[12], moment(&faded, at)[0]);
                assert!((x - 1000. * (1. - rest)).abs() < 0.07, "{a} {seconds} {lazy} {at}: {x} {rest}");
                assert!((level - rest).abs() < 0.0011, "{a} {seconds} {lazy} {at}: {level} {rest}");
            }
        }
    }
    let turned = run("rotation: on ? [360, 0] : []", 60., 6, false);
    assert!(turned.len() < 200, "{}", turned.len());
}

#[test]
fn hosted_turn_and_fade_are_one_run_under_the_static_parent_opacity() {
    use super::{host, motion_tests::{change, hosted, test_document}};
    let source = r#"state on = false
        ZStack(alignment: .topLeading) {
            ZStack {
                Media("probe").frame(width: 40, height: 24).opacity(0.5)
            }.frame(width: 40, height: 24).keyframes(
                rotation: on ? [0, 90] : [], x: on ? [0, 20] : [],
                opacity: on ? [0.2, 1] : [], duration: 0.4, curve: "linear")
        }.opacity(0.5).fillWidth().fillHeight()"#;
    let id = hosted(host::tests::hosted_document(&test_document(source), 1));
    change(id, 0.5, false);
    change(id, 1., true);
    let (rest, flags) = slot_probe_corners(id);
    assert_eq!(flags & 37, 0);
    let tracks = slot_tracks(id);
    let [(6, turn, poses), (9, fade, levels)] = &tracks[..] else { panic!("tracks: {}", tracks.len()) };
    assert_eq!(turn, fade);
    let [x, y, w, h] = rest_frame(rest);
    for (time, level) in [(0., 0.05), (0.5, 0.15), (1., 0.25)] {
        let actual = moment(levels, time)[0];
        assert!((actual - level).abs() < 1e-6, "{time}: {actual}");
        let pose = Matrix(moment(poses, time).try_into().unwrap());
        let corners = project_corners([x, y, w, h], pose);
        let angle = time * std::f64::consts::FRAC_PI_2;
        let expected = rest.map(|[a, b]| {
            let (dx, dy) = (a - x - w / 2., b - y - h / 2.);
            [x + w / 2. + dx * angle.cos() - dy * angle.sin() + 20. * time,
                y + h / 2. + dx * angle.sin() + dy * angle.cos()]
        });
        assert_corners_near(corners, expected, "native turn");
    }
    assert!(crate::free(id));
}

#[test]
fn hosted_media_follows_the_matrix_keyframes_of_its_own_and_of_its_ancestors() {
    use super::{host, motion_tests::{change, hosted, schedule, test_document, test_page}, queries};
    let still = "[1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]";
    for frames in [
        format!("matrix: on ? [[0.8, 0, 0, 0, 0, 0.6, 0.8, -0.002, 0, -0.8, 0.6, 0, 15, 25, 0, 1], {still}] : []"),
        format!("matrix: on ? [[1, 0, 0, 0.001, 0, 0.8, 0, -0.002, 0, 0, 1, 0, 15, 25, 0, 1], {still}] : [], opacity: on ? [0.5, 1] : []"),
        format!("matrix: on ? [[1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -0.002, 0, 0, 0, 1], {still}] : [], x: on ? [20, 0] : [], y: on ? [10, 0] : []"),
        format!("matrix: on ? [[1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 40, 0, 0, 1], {still}, {still}] : [], times: [0, 0.25, 1]"),
    ] {
        let keys = format!(r#".keyframes({frames}, duration: 0.4, curve: "linear")"#);
        let own = format!(r#"Media("probe").frame(width: 40, height: 24){keys}"#);
        let outer = format!(r#"ZStack {{ Media("probe").frame(width: 40, height: 24) }}.frame(width: 40, height: 24){keys}"#);
        for media in [own, outer] {
            let source = format!(r#"state on = false
                ZStack(alignment: .topLeading) {{
                    ZStack {{ Rect().fill("blue").frame(width: 40, height: 24).id("twin") }}.frame(width: 40, height: 24){keys}
                    {media}
                }}.fillWidth().fillHeight()"#);
            let pages = [test_page(&source), hosted(host::tests::hosted_document(&test_document(&source), 1))];
            for page in pages { change(page, 0.5, false); }
            let rest = slot_probe_corners(pages[0]).0;
            for time in [1., 1.05, 1.2, 1.3, 1.5] {
                for page in pages { change(page, time, true); }
                let [(drawn, flags), (still, mac)] = pages.map(slot_probe_corners);
                assert_eq!((flags & 5, mac & 37), (0, 0));
                assert_corners_near(still, rest, "the hosted view rests under its animation");
                assert_corners_near(drawn, drawn_twin_corners(pages[0]), &format!("{frames} at {time}"));
                if time == 1. || time == 1.5 { assert_eq!(max_corner_shift(drawn, rest) > 1., time == 1.); }
                if time == 1. && frames.contains(", x: on") {
                    let slot = queries::query(pages[0], &[Input::Text("mediaSlots")]).unwrap();
                    let number = |i: usize| f64::from_le_bytes(slot[74 + i * 8..82 + i * 8].try_into().unwrap());
                    assert_eq!((number(11), number(12), number(13)), (-0.002, 20., 10.));
                }
                let tracks = slot_tracks(pages[1]);
                let next = schedule(pages[1]);
                if time == 1.5 { assert_eq!((tracks.len(), next), (0, (false, f64::INFINITY))); continue }
                assert!(!next.0 && (next.1 - 1.4).abs() < 1e-9, "{frames} at {time}: {next:?}");
                let [(6, span, rows)] = &tracks[..] else { panic!("{frames}: {}", tracks.len()) };
                assert_eq!(*span, [1., 0.4, 0., 1., 0.]);
                let shown = project_corners(rest_frame(rest), Matrix(moment(rows, (time - 1.) / 0.4).try_into().unwrap()));
                assert_corners_near(shown, drawn, &format!("hosted {frames} at {time}"));
            }
            for page in pages { assert!(crate::free(page)); }
        }
    }
}

#[test]
fn a_hosted_view_rides_the_keyframes_around_it_like_a_drawn_one() {
    use super::motion_tests::{change, test_page};
    for direction in ["leftToRight", "rightToLeft"] {
        for keys in [
            "x: on ? [20, 0] : [], y: on ? [-50, 0] : []",
            "scale: on ? [0.5, 1] : []",
            "y: on ? [-50, 0] : [], delay: 0.25",
        ] {
            let id = test_page(&format!(r#"state on = false
                ZStack(alignment: .topLeading) {{
                    ZStack(alignment: .topLeading) {{
                        Rect().fill("blue").frame(width: 80, height: 40).margin(leading: 10, top: 10).id("twin")
                        Media("probe").frame(width: 80, height: 40).margin(leading: 10, top: 10)
                    }}.frame(width: 200, height: 100).keyframes({keys}, duration: 1, curve: "linear").margin(leading: 20, top: 100)
                }}.frame(width: 300, height: 300).keyframes(scale: on ? [0.5, 1] : [], duration: 2, curve: "linear").layoutDirection(.{direction})"#));
            change(id, 0.5, false);
            let still = slot_probe_corners(id).0;
            for time in [1., 1.2, 1.5, 2.1, 3.1] {
                change(id, time, true);
                let shown = slot_probe_corners(id).0;
                assert_corners_near(shown, drawn_twin_corners(id), &format!("{direction} {keys} at {time}"));
                assert_eq!(max_corner_shift(shown, still) > 1., time < 3., "{direction} {keys} at {time}");
            }
            change(id, 3.2, false);
            assert_corners_near(slot_probe_corners(id).0, still, keys);
            assert!(crate::free(id));
        }
    }
}

#[test]
fn a_hosted_view_repeats_keyframes_like_a_drawn_one() {
    use super::motion_tests::{change, test_page};
    let keys = r#".keyframes(y: on ? [0, 10] : [], opacity: on ? [1, 0.5] : [], duration: 1, repeat: 1000, autoreverse: true, curve: "linear")"#;
    for (own, around) in [(keys, ""), ("", keys)] {
        let id = test_page(&format!(r#"state on = false
            ZStack(alignment: .topLeading) {{
                ZStack(alignment: .topLeading) {{
                    Rect().fill("blue").frame(width: 80, height: 40){own}.margin(leading: 30, top: 110).id("twin")
                    Media("probe").frame(width: 80, height: 40){own}.margin(leading: 30, top: 110)
                }}.frame(width: 300, height: 300){around}
            }}.frame(width: 300, height: 300)"#));
        change(id, 0.5, false);
        for (time, down) in [(1., 0.), (1.5, 5.), (2.25, 7.5), (3.25, 2.5), (601.5, 5.)] {
            change(id, time, true);
            let shown = slot_probe_corners(id).0;
            assert_corners_near(shown, drawn_twin_corners(id), &format!("{time}"));
            assert!((shown[0][1] - 110. - down).abs() < 1e-6, "{time}: {shown:?}");
            let packet = super::queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
            assert_eq!((packet[65] & 252, &packet[66..74]), (4, &[0; 8][..]), "{time}");
            let levels = [57, 106, 114].map(|at| f64::from_le_bytes(packet[at..at + 8].try_into().unwrap()));
            let level = 1. - down / 20.;
            let wanted = if around.is_empty() { [1., 1., level] } else { [level, 1., 1.] };
            assert!(levels.iter().zip(wanted).all(|(a, b)| (a - b).abs() < 1e-6), "{time}: {levels:?}");
        }
        assert!(crate::free(id));
    }
}

#[test]
fn the_keyframes_around_a_hosted_view_begin_with_the_first_step_of_the_page() {
    use super::{Output, motion_tests::test_document, step};
    let document = test_document(r#"ZStack(alignment: .topLeading) {
        ZStack(alignment: .topLeading) { Media("probe").frame(width: 80, height: 40) }.keyframes(y: [-50, 0], duration: 1, curve: "linear").margin(leading: 20, top: 100)
    }.frame(width: 300, height: 300)"#);
    let id = super::host::tests::deferred_document_with(&document, 1, 4096);
    for (time, top) in [(5f64, 50.), (5.5, 75.), (6.1, 100.)] {
        let at = [b"LPI0".as_slice(), &time.to_le_bytes()].concat();
        assert_eq!(step(id, Some(&at), Output::Advance).state, crate::DONE);
        let shown = played_corners(id, "mediaUpdates", true)[0][1];
        assert!((shown - top).abs() < 1e-6, "{time}: {shown}");
    }
    assert!(crate::free(id));
}

#[test]
fn what_cuts_a_hosted_view_is_shown_where_the_card_is_drawn() {
    use super::motion_tests::{change, test_page};
    let down = r#".keyframes(y: on ? [-50, 0] : [], duration: 1, curve: "linear")"#;
    let grows = r#".keyframes(scale: on ? [0.5, 1] : [], x: on ? [30, 0] : [], duration: 1, curve: "linear")"#;
    let slides = format!(r#"{down}.margin(leading: 20, top: on ? 140 : 100).animation(duration: 0.4, curve: "linear")"#);
    let scaled = r#".scale(on ? 1 : 0.5).animation(duration: 0.4, curve: "linear")"#;
    let moved = format!(".offset(x: 6){grows}");
    let mirrored = format!(".scaleX(-1){down}");
    for (own, card) in [("", down), (down, ""), (down, grows), (grows, &moved), ("", &slides), ("", scaled), (scaled, scaled), (grows, &mirrored), (&mirrored, down)] {
        let id = test_page(&format!(r#"state on = false
            ZStack(alignment: .topLeading) {{
                ZStack(alignment: .topLeading) {{
                    Rect().fill("blue").frame(width: 200, height: 100).id("twin")
                    Media("probe").frame(width: 80, height: 40){own}.margin(leading: 10, top: 10)
                }}.frame(width: 200, height: 100).cornerRadius(40).clip(){card}.margin(leading: 20, top: 100)
            }}.frame(width: 300, height: 300)"#));
        change(id, 0.5, false);
        for time in [1., 1.25, 1.5, 2.5] {
            change(id, time, true);
            let slot = queried_media(id, "mediaUpdates", true);
            let float = |at: usize| f64::from_le_bytes(slot[at..at + 8].try_into().unwrap());
            assert_eq!((slot[70..74].to_vec(), slot[74]), (1u32.to_le_bytes().to_vec(), 0), "{own} {card} at {time}");
            let after = 74 + 1 + 64 + 2;
            let pose = match slot[65] & 36 {
                0 => Matrix::IDENTITY,
                4 => Matrix([float(after + 16), 0., 0., 0., 0., float(after + 24), 0., 0., 0., 0., 1., 0., float(after), float(after + 8), 0., 1.]),
                _ => Matrix(std::array::from_fn(|i| float(after + i * 8))),
            };
            let clip = project_corners([75, 83, 91, 99].map(float), pose);
            let bounds = |corners: [[f64; 2]; 4]| [0, 1].map(|i| corners.map(|c| c[i]).iter().fold([f64::INFINITY, f64::NEG_INFINITY], |[low, high], v| [low.min(*v), high.max(*v)]));
            let (got, want) = (bounds(clip), bounds(drawn_twin_corners(id)));
            assert!(got.iter().flatten().zip(want.iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-6), "{own} {card} at {time}: {got:?} {want:?}");
        }
        assert!(crate::free(id));
    }
}

#[test]
fn a_hosted_view_joins_restarts_and_leaves_the_motion_around_it() {
    use super::motion_tests::{change_slot, test_page};
    let id = test_page(r#"state run = 0
        ZStack(alignment: .topLeading) {
            ZStack(alignment: .topLeading) {
                if run != 1 { Media("probe").frame(width: 80, height: 40).margin(leading: 10, top: 10) }
            }.frame(width: 200, height: 100).keyframes(y: run < 4 ? [-50, 0] : [], opacity: run < 4 ? [0.2, 1] : [], duration: 1, curve: "linear", restart: run >= 3)
                .margin(leading: 20, top: 100)
        }.frame(width: 300, height: 300).opacity(0.5).keyframes(opacity: run == 3 ? [0.5, 1] : [], duration: 1, curve: "linear")"#);
    for (time, run, top, opacity) in [
        (0.5, 0, 85., 0.3), (0.6, 1, 0., 0.), (0.75, 2, 97.5, 0.4), (3., 2, 110., 0.5),
        (4., 3, 60., 0.1), (4.5, 3, 85., 0.45), (4.6, 4, 110., 0.5),
    ] {
        change_slot(id, time, Input::Int(run));
        let packet = super::queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
        assert_eq!(packet[0], u8::from(run != 1), "{time}");
        if run == 1 { continue }
        let shown = f64::from_le_bytes(packet[57..65].try_into().unwrap());
        assert_eq!(slot_probe_corners(id).0[0], [30., top], "{time}");
        assert!((shown - opacity).abs() < 1e-9, "{time}: {shown}");
    }
    assert!(crate::free(id));
}

#[test]
fn a_hosted_view_in_a_presented_element_stays_while_the_element_moves() {
    use super::motion_tests::{change, test_page};
    let id = test_page(r#"state on = false
        ZStack(alignment: .topLeading) {
            ZStack(alignment: .topLeading) { Media("probe").frame(width: 80, height: 40).margin(leading: 10, top: 10) }
                .frame(width: 200, height: 100).clip().keyframes(y: on ? [-50, 0] : [], opacity: on ? [0, 1] : [], duration: 1, curve: "linear").margin(leading: 20, top: 100).id("card")
        }.frame(width: 300, height: 300)"#);
    change(id, 0.5, false);
    let card = {
        let handle = super::find::<super::PageHandle>(id).unwrap();
        let mut guard = handle.lock().unwrap();
        let page = &mut guard.as_mut().unwrap().page;
        let at = page.named_instance("card").unwrap();
        page.snapshot().unwrap().session.instances()[at as usize].identity.0 as i64
    };
    let kinds = [Input::Int(Kind::Media as i64)];
    for (time, y) in [(1., -50.), (1.5, -25.), (2.5, 0.)] {
        change(id, time, true);
        for presented in [&[][..], &[Input::Int(card)]] {
            let sent = super::queries::query(id, &[Input::Text("mediaSlots"), Input::List(&kinds), Input::Int(0), Input::Bool(true), Input::List(presented)]).unwrap();
            let number = |at: usize| f64::from_le_bytes(sent[at..at + 8].try_into().unwrap());
            let corner = if presented.is_empty() { [30., 110.] } else { [10., 10.] };
            assert_eq!([45, 53, 61, 69].map(number), [corner[0], corner[1], 80., 40.], "{time}");
            assert_eq!(sent[85] & 36, if presented.is_empty() { 4 } else { 0 }, "{time}");
            if presented.is_empty() { assert_eq!(number(169), y); } else { assert_eq!(number(77), 1., "{time}"); }
        }
    }
    assert!(crate::free(id));
}

#[test]
fn hosted_media_shows_only_what_its_moving_window_lets_through() {
    use super::{Output, motion_tests::{packet, test_page}, queries, step};
    let id = test_page(r#"state on = false
        ZStack(alignment: .topLeading) {
            Media("probe").frame(width: 100, height: 60).keyframes(
                matrix: on ? [[1, 0, 0, 0, 0, 0.7071, 0.7071, -0.0014, 0, -0.7071, 0.7071, 0, 0, 0, 0, 1], [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]] : [],
                maskRect: on ? [[-1000, 30, 2000, 1000], [-1000, -1000, 2000, 2000]] : [], duration: 0.5, curve: "linear")
        }.fillWidth().fillHeight()"#);
    let slot = |controls| {
        let bytes = queries::query(id, &[Input::Text("mediaSlots"), Input::List(&[Input::Int(Kind::Media as i64)]), Input::Int(0), Input::Bool(controls)]).unwrap();
        bytes[24..].to_vec()
    };
    assert_eq!(step(id, Some(&packet(Some(true), None)), Output::Advance).state, crate::DONE);
    let float = |p: &[u8], at: usize| f64::from_le_bytes(p[at..at + 8].try_into().unwrap());
    let rect = |p: &[u8], at: usize| [0, 1, 2, 3].map(|i| float(p, at + i * 8));
    let own = Matrix([1., 0., 0., 0., 0., 0.7071, 0.7071, -0.0014, 0., -0.7071, 0.7071, 0., 0., 0., 0., 1.]);
    let window = slot(false);
    assert_eq!((window[61] & 1, u32::from_le_bytes(window[66..70].try_into().unwrap())), (0, 1));
    let start = rect(&window, 75);
    let size = u32::from_le_bytes(window[117..121].try_into().unwrap()) as usize;
    let path = std::str::from_utf8(&window[121..121 + size]).unwrap();
    let points: Vec<f64> = path.split(|c: char| !(c.is_ascii_digit() || ".-e".contains(c))).filter_map(|n| n.parse().ok()).collect();
    let shown: Vec<_> = points.chunks(2).map(|q| {
        let (x, y) = (q[0] + start[0] - 50., q[1] + start[1] - 30.);
        30. + (x * own.0[1] + y * own.0[5]) / (x * own.0[3] + y * own.0[7] + own.0[15])
    }).collect();
    assert!(shown.iter().all(|&y| y >= 30. - 1e-6) && shown.iter().any(|y| (y - 30.).abs() < 1e-6) && shown.iter().any(|&y| y > 40.), "{shown:?}");
    assert_eq!(rect(&slot(true), 71), [-1000., 30., 2000., 1000.]);
    assert!(crate::free(id));
}

#[test]
fn a_hosted_view_gets_its_tilt_and_its_window_once() {
    use super::{host, motion_tests::{change, hosted, schedule, test_document, test_page}};
    let tilt = "[1, 0, 0, 0, 0, 0.7071, 0.7071, -0.0014, 0, -0.7071, 0.7071, 0, 0, 0, 0, 1], [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]";
    for (tilts, more) in [(true, ""), (false, ""), (true, "opacity: on ? [0.2, 1] : [], times: [0, 1], since: on ? 1 : 0, ")] {
        let matrix = if tilts { format!("{more}matrix: on ? [{tilt}] : [], ") } else { String::new() };
        let source = format!(r#"state on = false
            ZStack(alignment: .topLeading) {{
                Rect().fill("blue").frame(width: 100, height: 60).keyframes({matrix}duration: 0.4, curve: "linear").id("twin")
                Media("probe").frame(width: 100, height: 60)
                    .keyframes({matrix}maskRect: on ? [[-1000, 30, 2000, 1000], [-1000, -10, 2000, 1040]] : [], duration: 0.4, curve: "linear")
            }}.fillWidth().fillHeight()"#);
        let pages = [test_page(&source), hosted(host::tests::hosted_document(&test_document(&source), 1))];
        for page in pages { change(page, 0.5, false); }
        let rest = rest_frame(slot_probe_corners(pages[1]).0);
        for time in [1., 1.1, 1.3] {
            for page in pages { change(page, time, true); }
            let progress = (time - 1.) / 0.4;
            let next = schedule(pages[1]);
            assert!(!next.0 && (next.1 - 1.4).abs() < 1e-9, "{next:?}");
            let tracks = slot_tracks(pages[1]);
            assert_eq!(tracks.iter().map(|track| track.0).collect::<Vec<_>>(), if tilts { vec![6, 8] } else { vec![7] });
            assert!(tracks.iter().all(|track| track.1 == [1., 0.4, 0., 1., f64::from(more.contains("since"))]));
            let edge = rest[1] + 30. - 40. * progress;
            let shown = moment(&tracks[tracks.len() - 1].2, progress);
            if !tilts {
                assert!((rest[0] + shown[0] + 1000.).abs() < 1e-6 && (rest[1] + shown[1] - edge).abs() < 1e-6 && shown[2] == 2000.);
                continue;
            }
            let pose = Matrix(moment(&tracks[0].2, progress).try_into().unwrap());
            assert_corners_near(project_corners(rest, pose), drawn_twin_corners(pages[0]), "tilted");
            let points = shown.chunks(2).map(|p| project_corners([rest[0] + p[0], rest[1] + p[1], 0., 0.], pose)[0][1]);
            let top = points.fold(f64::INFINITY, f64::min);
            assert!((top - edge).abs() < 0.2, "{time}: {top} {edge}");
        }
        for page in pages { change(page, 1.5, true); }
        assert_eq!((slot_tracks(pages[1]).len(), schedule(pages[1])), (0, (false, f64::INFINITY)));
        for page in pages { assert!(crate::free(page)); }
    }
}

#[test]
fn a_media_slot_carries_only_the_values_its_handlers_read() {
    use super::{motion_tests::test_page, queries};
    for (handler, expected) in [
        ("", [false, false]),
        (".onChange { emit(\"loaded\", newValue) }", [false, false]),
        (".onChange { emit(\"loaded\", part.name) }", [false, true]),
        (".onChange { after(0.1) { emit(\"loaded\", row.text) } }", [true, false]),
        (".onTap { emit(\"tapped\", row.text) }.onChange { emit(\"loaded\", part.name) }", [true, true]),
    ] {
        let id = test_page(&format!(r#"ZStack {{
            for row in [["text": "the message"]] {{
                for part in [["name": "the emoji"]] {{ Media("picture").frame(width: 20, height: 20){handler} }}
            }}
        }}"#));
        let slots = queries::query(id, &[Input::Text("mediaSlots")]).unwrap();
        let carried = ["the message", "the emoji"].map(|text| slots.windows(text.len()).any(|bytes| bytes == text.as_bytes()));
        assert_eq!(carried, expected, "{handler}");
        assert!(crate::free(id));
    }
}

#[test]
fn a_hosted_view_says_that_it_or_a_view_above_it_leaves_and_how_it_moves_itself() {
    use super::{motion_tests::test_page, queries};
    let kinds = [Input::Int(Kind::Media as i64)];
    let carries = |view: &str, controls: bool, part: &[u8]| {
        let id = test_page(&format!("ZStack {{ {view} }}"));
        let request = [Input::Text(if controls { "mediaUpdates" } else { "mediaSlots" }), Input::List(&kinds), Input::Int(0), Input::Bool(controls)];
        let slots = queries::query(id, &request).unwrap();
        assert!(crate::free(id));
        slots.windows(part.len()).any(|bytes| bytes == part)
    };
    let media = r#"Media("m").frame(width: 50, height: 40)"#;
    for (transition, expected) in [("fade|fade", true), ("fade", false)] {
        let id = test_page(&format!(r#"ZStack {{ {media}.transition("{transition}") }}"#));
        let mut row = [0; 2048];
        assert_eq!(super::element_into(id, 1, &mut row).state, crate::DONE);
        assert_eq!(row.windows(3).any(|bytes| bytes == b"\xff\x3f\x07"), expected, "{transition}");
        assert!(crate::free(id));
    }
    let id = test_page(r#"ZStack { Toggle(value: false).frame(width: 50, height: 40).transition("fade|fade") }"#);
    let moving = two_moving("", r#"x: [0, 9], duration: 1).transition("fade|fade").keyframes(x: [0, 9]"#);
    for (id, mode, kind, expected) in [
        (id, "mediaUpdates", Kind::Toggle, true),
        (id, "mediaSlots", Kind::Toggle, false),
        (moving, "mediaSlots", Kind::Media, true),
        (moving, "movingMedia", Kind::Media, false),
    ] {
        let kinds = [Input::Int(kind as i64)];
        let slots = queries::query(id, &[Input::Text(mode), Input::List(&kinds), Input::Int(0), Input::Bool(mode == "mediaUpdates")]).unwrap();
        assert!(slots[8..12] != [0; 4], "{mode}");
        assert_eq!(slots.windows(3).any(|bytes| bytes == b"\xff\x3f\x07"), expected, "{mode}");
    }
    assert!(crate::free(id) && crate::free(moving));
    for controls in [false, true] {
        for (view, expected) in [
            (format!(r#"{media}.transition("fade|")"#), true),
            (format!(r#"{media}.transition("none|none")"#), true),
            (media.to_string(), false),
            (format!(r#"{media}.transition("fade")"#), false),
            (format!(r#"{media}.transition("none")"#), false),
            (format!(r#"ZStack {{ {media} }}.transition("fade|fade")"#), true),
            (format!(r#"ZStack {{ ZStack {{ {media} }} }}.transition("fade|fade")"#), true),
            (format!(r#"ZStack {{ {media} }}.transition("fade")"#), false),
            (format!("ZStack {{ Rect().transition(\"fade|fade\")\n{media} }}"), false),
        ] {
            assert_eq!(carries(&view, controls, b"\xff\x3f\x07"), expected, "{view} {controls}");
        }
        for (animation, moves, glides) in [
            ("", false, true),
            (".animation(0.4)", true, false),
            (r#".animation(duration: 0.4, curve: "linear", delay: 0.1)"#, true, true),
            (".animation(spring: 0.4, bounce: 0.2)", true, true),
        ] {
            let view = format!(r#"{media}.transition("fade|fade"){animation}"#);
            let carried = [&b"\x04\0\0\0move\x07"[..], b"\x05\0\0\0glide\x07"].map(|part| carries(&view, controls, part));
            assert_eq!(carried, [moves, glides], "{animation} {controls}");
        }
    }
}

#[cfg(test)]
struct Slots {
    cursor: i64,
    removed: Vec<Vec<Track>>,
    enters: Vec<Vec<Track>>,
}

#[cfg(test)]
fn entering(stage: &super::stage::Stage, at: u32) -> Option<Vec<Track>> {
    let mut bytes = vec![0; 1 << 16];
    let answer = super::element_into(stage.id, at, &mut bytes);
    assert_eq!((answer.state, answer.id), (crate::DONE, 0));
    bytes.windows(9).position(|part| part == b"\x05\0\0\0enter").map(|at| tracks_at(&bytes, at + 9).0)
}

#[cfg(test)]
pub(crate) fn exit_of(id: u64, key: i64) -> Vec<Track> { exit_after(id, key, true) }

#[cfg(test)]
fn exit_after(id: u64, key: i64, entered: bool) -> Vec<Track> {
    tracks_at(&super::queries::query(id, &[Input::Text("hostedExit"), Input::Int(key), Input::Bool(entered)]).unwrap(), 0).0
}

#[cfg(test)]
fn slots(id: u64, since: i64, controls: bool) -> Slots {
    let mode = Input::Text(if controls { "mediaUpdates" } else { "mediaSlots" });
    let packet = super::queries::query(id, &[mode, Input::List(&[Input::Int(Kind::Media as i64)]), Input::Int(since), Input::Bool(controls)]).unwrap();
    let count = |at: usize| u32::from_le_bytes(packet[at..at + 4].try_into().unwrap());
    let gone = Some(count(12)).filter(|&gone| gone != u32::MAX).unwrap_or(0);
    let mut at = 16 + 8 * gone as usize;
    let removed = packet[16..at].chunks_exact(8).map(|key| exit_of(id, i64::from_le_bytes(key.try_into().unwrap()))).collect();
    let enters = (0..count(8)).filter_map(|_| {
        let record = at + 4..at + 4 + count(at) as usize;
        at = record.end;
        let name = b"\x05\0\0\0enter";
        let found = packet[record.clone()].windows(name.len()).position(|bytes| bytes == name)?;
        Some(tracks_at(&packet, record.start + found + name.len()).0)
    }).collect();
    Slots { cursor: i64::from_le_bytes(packet[..8].try_into().unwrap()), removed, enters }
}

#[cfg(test)]
fn pose_of(tracks: &[Track], time: f64) -> [f64; 4] {
    let at = |kind: u8| tracks.iter().find(|track| track.0 == kind).map(|(_, span, rows)| moment(rows, ((time - span[0]) / span[1]).clamp(0., 1.)));
    let turn = at(6).unwrap_or_else(|| Matrix::IDENTITY.0.to_vec());
    [turn[0], turn[12], turn[13], at(9).map_or(1., |level| level[0])]
}

#[cfg(test)]
#[track_caller]
fn assert_pose(tracks: &[Track], time: f64, wanted: [f64; 4]) {
    let found = pose_of(tracks, time);
    assert!(found.iter().zip(wanted).zip([0.002, 0.0625, 0.0625, 0.002]).all(|((a, b), by)| (a - b).abs() <= by), "{found:?} is not {wanted:?} at {time}");
}

#[test]
fn a_hosted_view_enters_and_leaves_with_every_view_above_it_that_does() {
    use super::motion_tests::{change, test_page};
    let media = r#"Media("m").frame(width: 50, height: 40)"#;
    let own = r#".transition("slideLeft@40/0.4/linear|fade/0.2/linear")"#;
    let grows = r#".frame(width: 100, height: 100, alignment: .topLeading).transition("grow@0.5/0.4/linear|shrink@0.5/0.4/linear")"#;
    let slides = r#".transition("slideBottom@30/0.4/linear|slideTop@30/0.4/linear")"#;
    for (view, enters, leaves) in [
        (format!("{media}{own}"), [1., -20., 0., 1.], [1., 0., 0., 0.5]),
        (format!("ZStack {{ {media} }}{slides}"), [1., 0., 15., 1.], [1., 0., -7.5, 1.]),
        (format!("ZStack {{ {media}{own} }}{slides}"), [1., -20., 15., 1.], [1., 0., -7.5, 0.5]),
        (format!("ZStack(alignment: .topLeading) {{ {media} }}{grows}"), [0.75, 6.25, 7.5, 0.5], [0.875, 3.125, 3.75, 0.75]),
        (format!("ZStack {{ ZStack(alignment: .topLeading) {{ {media}{own} }}{grows} }}{slides}"), [0.75, -8.75, 22.5, 0.5], [0.875, 3.125, -3.75, 0.375]),
    ] {
        for controls in [false, true] {
            let id = test_page(&format!("state open = false\nZStack {{ if open {{ {view} }} }}"));
            let first = slots(id, 0, controls);
            change(id, 1., true);
            let shown = slots(id, first.cursor, controls);
            let [tracks] = &shown.enters[..] else { panic!("{view}") };
            assert!(tracks.iter().all(|(_, [start, duration, rest @ ..], _)| *start == 1. && (duration - 0.4).abs() < 1e-9 && *rest == [0., 1., -1.]), "{view}");
            assert_pose(tracks, 1.2, enters);
            assert_pose(tracks, 1.4, [1., 0., 0., 1.]);
            let mut followed = Default::default();
            moving_tracks(id, &mut followed);
            assert!(slot_tracks(id).is_empty() && followed.1.values().all(Vec::is_empty), "{view} moves twice");
            change(id, 2., false);
            let gone = slots(id, shown.cursor, controls);
            let [tracks] = &gone.removed[..] else { panic!("{view}") };
            assert_pose(tracks, 2., [1., 0., 0., 1.]);
            assert_pose(tracks, 2.1, leaves);
            assert!(crate::free(id));
        }
    }
}

#[test]
fn a_hosted_view_exchanged_alone_goes_at_once_and_a_new_one_with_its_key_has_no_exit() {
    use super::motion_tests::{change, test_page};
    let media = r#"Media("m").frame(width: 50, height: 40)"#;
    let slides = r#".transition("slideLeft@40/0.4/linear|slideRight@40/0.4/linear")"#;
    for controls in [false, true] {
        let id = test_page(&format!("state open = false\nZStack {{ ZStack {{ for step in [open] key step {{ {media} }} }}{slides} }}"));
        let first = slots(id, 0, controls);
        change(id, 1., true);
        let next = slots(id, first.cursor, controls);
        assert_eq!((&next.removed[..], &next.enters[..]), (&[Vec::new()][..], &[][..]), "{controls}");
        assert!(crate::free(id));

        let id = test_page(&format!("state open = true\nZStack {{ if open {{ ZStack {{ {media} }}{slides}.id(\"same\") }} }}"));
        let mut cursor = slots(id, 0, controls).cursor;
        change(id, 1., false);
        let gone = slots(id, cursor, controls);
        assert_pose(&gone.removed[0], 1.1, [1., 10., 0., 1.]);
        cursor = gone.cursor;
        change(id, 1.2, true);
        let back = slots(id, cursor, controls);
        assert!(back.removed.is_empty() && back.enters.len() == 1, "{controls}");
        assert_pose(&back.enters[0], 1.2, [1., -40., 0., 1.]);
        assert_pose(&back.enters[0], 1.6, [1., 0., 0., 1.]);
        assert!(crate::free(id));

        for (view, around, is_public) in [
            (format!("if !open {{ ZStack {{ {media} }}{slides} }}"), "", true),
            (format!("if !open {{ ZStack {{ {media} }}{slides} }}"), ".preventsCapture(open)", false),
            (format!("if !open {{ ZStack {{ ZStack {{ {media} }}{slides} }} }}"), ".preventsCapture(open)", false),
            (format!("ZStack {{ {media} }}{slides}"), ".preventsCapture(open)", false),
            (format!("if !open {{ ZStack {{ {media} }}{slides} }}"), ".preventsCapture()", false),
            (format!("if !open {{ ZStack {{ {media}.preventsCapture() }}{slides} }}"), "", false),
        ] {
            let id = test_page(&format!("state open = false\nZStack {{ ZStack {{ {view} }}{around} }}"));
            let mode = Input::Text(if controls { "mediaUpdates" } else { "mediaSlots" });
            let shown = super::queries::query(id, &[mode, Input::List(&[Input::Int(Kind::Media as i64)]), Input::Int(0), Input::Bool(controls), Input::List(&[]), Input::Bool(true)]).unwrap();
            let key = i64::from_le_bytes(shown[25..33].try_into().unwrap());
            change(id, 1., true);
            assert_eq!(!exit_of(id, key).is_empty(), is_public, "{view} {around} {controls}");
            assert!(crate::free(id));
        }
    }
}

#[test]
fn a_hosted_view_in_a_page_that_slides_in_has_both_motions_once() {
    use super::motion_tests::{change, test_page};
    let view = r#"ZStack(alignment: .topLeading) { Media("m").frame(width: 50, height: 40) }.frame(width: 100, height: 100, alignment: .topLeading).transition("grow@0.5/0.4/linear|shrink@0.5/0.4/linear")"#;
    for controls in [false, true] {
        let id = test_page(&format!(r#"state on = false
            ZStack(alignment: .topLeading) {{
                if on {{ ZStack(alignment: .topLeading) {{ {view} }}.frame(width: 400, height: 300).id("new") }} else {{ Rect().frame(width: 400, height: 300).id("old") }}
            }}.frame(width: 400, height: 300).clip().contentTransition("pushFromRight")"#));
        change(id, 0.5, false);
        slots(id, 0, controls);
        let mode = Input::Text(if controls { "mediaUpdates" } else { "mediaSlots" });
        let [first, later, end] = [1., 1.05, 3.].map(|time| {
            change(id, time, true);
            super::queries::query(id, &[mode, Input::List(&[Input::Int(Kind::Media as i64)]), Input::Int(0), Input::Bool(controls)]).unwrap()
        });
        let float = |packet: &[u8], at: usize| f64::from_le_bytes(packet[at..at + 8].try_into().unwrap());
        let field = |packet: &[u8], name: &[u8]| packet.windows(name.len()).position(|bytes| bytes == name).map(|at| at + name.len());
        assert!(float(&first, 45) > float(&later, 45) + 100. && float(&later, 45) > float(&end, 45) + 100.);
        assert_eq!([float(&first, 77), float(&end, 77)], [0., 1.]);
        assert_eq!(float(&first, field(&first, b"\x05\0\0\0level").unwrap() + 1), 1.);
        assert_pose(&tracks_at(&first, field(&first, b"\x05\0\0\0enter").unwrap()).0, 1.2, [0.75, 6.25, 7.5, 0.5]);
        assert!(crate::free(id));
    }
}

#[test]
fn a_hosted_view_that_leaves_while_it_enters_goes_on_from_what_is_shown() {
    use super::motion_tests::{change, test_page};
    let media = r#"Media("m").frame(width: 50, height: 40)"#;
    for view in [
        format!(r#"{media}.transition("grow@0.5/0.4/linear|shrink@0.25/0.4/linear")"#),
        format!(r#"ZStack {{ {media} }}.frame(width: 100, height: 100, alignment: .topLeading).transition("grow@0.5/0.4/linear|shrink@0.25/0.4/linear")"#),
        format!(r#"ZStack {{ {media} }}.transition("slideLeft@40/0.4/linear+fade|slideRight@40/0.4/linear")"#),
    ] {
        for controls in [false, true] {
            let id = test_page(&format!("state open = false\nZStack {{ if open {{ {view} }} }}"));
            let first = slots(id, 0, controls);
            change(id, 1., true);
            let shown = slots(id, first.cursor, controls);
            let drawn = pose_of(&shown.enters[0], 1.1);
            change(id, 1.1, false);
            let gone = slots(id, shown.cursor, controls);
            assert_pose(&gone.removed[0], 1.1, drawn);
            if view.contains("shrink") {
                assert!((pose_of(&gone.removed[0], 1.3)[3] - drawn[3] * 0.5).abs() < 0.002, "{view} {:?}", gone.removed[0]);
            }
            assert!(crate::free(id));
        }
    }
    for (side, value) in [("grow@0.2|shrink@0.2", 0), ("slideLeft@300|slideRight@300", 1)] {
        for view in [format!(r#"{media}.transition("{side}").animation(spring: 0.4)"#), format!(r#"ZStack {{ {media} }}.transition("{side}").animation(spring: 0.4)"#)] {
            let id = test_page(&format!("state open = false\nZStack {{ if open {{ {view} }} }}"));
            let first = slots(id, 0, false);
            change(id, 1., true);
            let shown = slots(id, first.cursor, false);
            change(id, 1.1, false);
            let gone = slots(id, shown.cursor, false);
            let speed = |tracks: &[Track], from: f64| (pose_of(tracks, from + 0.004)[value] - pose_of(tracks, from)[value]) / 0.004;
            let (before, after) = (speed(&shown.enters[0], 1.096), speed(&gone.removed[0], 1.1));
            assert!(before.abs() > 0.5 && (before - after).abs() < before.abs() * 0.35, "{view} {before} {after}");
            assert!(crate::free(id));
        }
    }
}

#[test]
fn a_hosted_view_added_while_its_parent_enters_joins_it_where_it_is() {
    for controls in [false, true] {
        let mut stage = super::stage::Stage::ready(r#"state open = false
            state filled = false
            ZStack { if open { ZStack {
                Rect().frame(width: 50, height: 40)
                if filled { Media("m").frame(width: 50, height: 40) }
            }.transition("slideLeft@40/0.4/linear|fade") } }"#);
        let mut cursor = slots(stage.id, 0, controls).cursor;
        stage.set("open", Input::Bool(true));
        stage.draw(1., &[]);
        cursor = slots(stage.id, cursor, controls).cursor;
        stage.set("filled", Input::Bool(true));
        stage.draw(1.1, &[]);
        let late = slots(stage.id, cursor, controls);
        assert_pose(&late.enters[0], 1.1, [1., -30., 0., 1.]);
        assert_pose(&late.enters[0], 1.4, [1., 0., 0., 1.]);
        assert!((late.enters[0][0].1[1] - 0.3).abs() < 1e-9);
        stage.draw(2., &[]);
        cursor = slots(stage.id, late.cursor, controls).cursor;
        stage.set("filled", Input::Bool(false));
        stage.draw(2.1, &[]);
        assert_eq!(slots(stage.id, cursor, controls).removed, [Vec::new()]);
    }
}

#[test]
fn a_hosted_view_in_a_row_enters_when_the_row_is_added_and_not_when_it_is_scrolled_to() {
    for controls in [false, true] {
        let mut stage = super::stage::Stage::ready(r#"state extra = false
            ScrollView { List { for row in (extra ? [100] : []) + range(0, 60) key row {
                ZStack { Media("m").frame(width: 50, height: 40) }.transition("slideLeft@30/0.3|slideRight@30/0.3")
            } } }"#);
        let mut cursor = 0;
        let mut enters = |stage: &mut super::stage::Stage, now| {
            stage.draw(now, &[]);
            let found = slots(stage.id, cursor, controls);
            cursor = found.cursor;
            found.enters.len()
        };
        assert_eq!(enters(&mut stage, 0.1), 0, "{controls}");
        stage.wheel([20., 20.], 0., -400.);
        assert_eq!(enters(&mut stage, 1.), 0, "{controls}");
        stage.wheel([20., 20.], 0., 400.);
        assert_eq!(enters(&mut stage, 2.), 0, "{controls}");
        stage.set("extra", Input::Bool(true));
        assert_eq!(enters(&mut stage, 3.), 1, "{controls}");
    }
}

#[test]
fn a_page_with_lists_hands_the_tracks_of_a_hosted_view_with_its_element_and_its_exit_when_asked() {
    let mut stage = super::stage::Stage::ready(r#"state open = false
        state step = 0
        ZStack {
            ScrollView { List { for row in [1, 2] key row { Text("row") } } }.frame(width: 100, height: 50)
            if open { ZStack { Media("m").frame(width: 50, height: 40).id("view") }.transition("slideLeft@40/0.4/linear|slideRight@40/0.4/linear") }
            for part in [step] key part { Media("n").frame(width: 50, height: 40).transition("fade|fade") }
        }"#);
    stage.set("open", Input::Bool(true));
    stage.draw(1., &[]);
    let (at, key) = (stage.instance("view"), stage.identity("view"));
    for _ in 0..2 { assert_pose(&entering(&stage, at).unwrap(), 1.1, [1., -30., 0., 1.]); }
    stage.draw(1.1, &[]);
    assert_eq!(entering(&stage, at), None);
    stage.set("open", Input::Bool(false));
    stage.draw(1.1, &[]);
    let gone = exit_of(stage.id, key as i64);
    assert_pose(&gone, 1.1, [1., -30., 0., 1.]);
    assert_pose(&gone, 1.5, [1., 40., 0., 1.]);
    assert_eq!(exit_of(stage.id, key as i64), []);

    for step in 1..200 {
        stage.set("step", Input::Int(step));
        stage.draw(1.1 + step as f64, &[]);
        let at = stage.page(|live| live.page.session().instances().iter().position(|item| item.kind == Kind::Media as u8).unwrap());
        entering(&stage, at as u32).unwrap();
        assert!(stage.page(|live| live.hosted_views.of.len().max(live.hosted_views.entering.len())) <= 70, "{step}");
    }
}

#[test]
fn a_page_forgets_the_hosted_views_that_came_and_went() {
    for controls in [false, true] {
        let mut stage = super::stage::Stage::ready(r#"state open = false
            ZStack { if open { ZStack { Media("m").frame(width: 50, height: 40).transition("fade|fade") }.transition("grow|shrink") } }"#);
        let mut cursor = 0;
        for step in 1..600 {
            stage.set("open", Input::Bool(step % 2 == 1));
            stage.draw(step as f64, &[]);
            let shown = slots(stage.id, cursor, controls);
            cursor = shown.cursor;
            assert_eq!((shown.enters.len(), shown.removed.len()), if step % 2 == 1 { (1, 0) } else { (0, 1) }, "{step}");
            assert!(shown.enters.iter().chain(&shown.removed).all(|tracks| !tracks.is_empty()), "{step}");
            assert!(stage.page(|live| live.hosted_views.of.len().max(live.hosted_views.entering.len())) <= 70, "{controls} {step}");
        }
    }
}

#[test]
fn a_hosted_view_whose_transition_is_gone_has_no_exit() {
    let mut stage = super::stage::Stage::ready(r#"state plain = false
        ZStack {
            ScrollView { List { for row in [1, 2] key row { Text("row") } } }.frame(width: 100, height: 50)
            Media("m").frame(width: 50, height: 40).id("view").transition(plain ? "" : "fade|fade")
        }"#);
    stage.draw(1., &[]);
    let (at, key) = (stage.instance("view"), stage.identity("view"));
    entering(&stage, at);
    assert!(stage.page(|live| live.hosted_views.exits(key)));
    stage.set("plain", Input::Bool(true));
    stage.draw(2., &[]);
    assert_eq!(entering(&stage, at), None);
    assert!(!stage.page(|live| live.hosted_views.exits(key)));
}

#[test]
fn a_transition_of_a_hosted_view_is_a_share_of_its_own_level_and_bounded_by_trust() {
    use super::motion_tests::{change, test_page};
    for (controls, longest) in [(false, 700.), (true, 600.)] {
        let id = test_page(r#"state open = false
            ZStack { if open { Media("m").frame(width: 50, height: 40).opacity(0.5).transition("fade/700/linear|fade/700/linear") } }.opacity(0.5)"#);
        let first = slots(id, 0, controls);
        change(id, 1., true);
        let shown = slots(id, first.cursor, controls);
        assert_eq!(shown.enters[0].iter().map(|track| (track.0, track.1[1], track.2.last().unwrap()[1])).collect::<Vec<_>>(), [(9, longest, 1.)]);
        change(id, 1000., false);
        let gone = slots(id, shown.cursor, controls);
        assert_eq!(gone.removed[0].iter().map(|track| (track.0, track.1[1], track.2.last().unwrap()[1])).collect::<Vec<_>>(), [(9, longest, 0.)]);
        assert!(crate::free(id));
    }
}

#[test]
fn a_spring_of_a_hosted_view_passes_the_values_of_the_system_spring_and_is_dense_enough_for_every_frame() {
    use super::motion_tests::{change, test_page};
    use loom_motion::{Curve, CurveKind};
    let soft = [(0., 0.), (0.05, 0.23223047), (0.1, 0.54477835), (0.25, 0.94203836), (0.4, 0.99440765), (0.5, 1.)];
    let stiff = [(0., 0.), (0.05, 0.16535917), (0.1, 0.47460994), (0.2, 0.94124013), (0.31, 1.0652264), (0.4, 1.0384783), (0.6, 0.99592507), (0.856, 1.)];
    for (transition, [mass, stiffness, damping], spring_duration, seconds, recorded, value) in [
        ("slideLeft@300/0.5/spring|fade", [3., 1000., 500.], 0.5, 0.5, &soft[..], 1),
        ("springGrow@0.5/0.856|fade", [5., 900., 88.], 0.856, 0.856, &stiff[..], 0),
    ] {
        for view in [format!(r#"Media("m").frame(width: 300, height: 40).transition("{transition}")"#), format!(r#"ZStack {{ Media("m").frame(width: 300, height: 40) }}.transition("{transition}")"#)] {
            let id = test_page(&format!("state open = false\nZStack {{ if open {{ {view} }} }}"));
            let first = slots(id, 0, true);
            change(id, 1., true);
            let tracks = &slots(id, first.cursor, true).enters[0];
            assert!(tracks.iter().all(|track| track.2.len() <= 64), "{transition}");
            let progress = |time: f64| {
                let at = pose_of(tracks, 1. + time)[value];
                if value == 1 { at / 300. + 1. } else { at * 2. - 1. }
            };
            for (time, wanted) in recorded {
                assert!((progress(*time) - wanted).abs() < 0.003, "{transition} {time} {} {wanted}", progress(*time));
            }
            let curve = Curve::new(CurveKind::Spring { mass, stiffness, damping, spring_duration }, seconds, 0.);
            let miss = (0..5000).map(|i| f64::from(i) * seconds / 5000.).map(|time| (progress(time) - curve.progress(time)).abs()).fold(0., f64::max);
            assert!(miss < 0.002, "{transition} {miss}");
            assert!(crate::free(id));
        }
    }
}

#[test]
fn a_hosted_view_plays_the_times_and_curves_of_its_own_sides_in_every_page() {
    use super::motion_tests::{change, test_page};
    let curves: [(&str, &[(f64, f64)]); 6] = [
        ("linear", &[(0.25, 0.25), (0.5, 0.5), (0.75, 0.75)]),
        ("easeIn", &[(0.25, 0.09346466), (0.5, 0.31535682), (0.75, 0.6218605)]),
        ("easeOut", &[(0.25, 0.37813953), (0.5, 0.6846432), (0.75, 0.9065353)]),
        ("easeInOut", &[(0.25, 0.12916191), (0.5, 0.5), (0.75, 0.8708381)]),
        ("spring 3 1000 500", &[(0.1, 0.2322305), (0.25, 0.6650152), (0.5, 0.94203836), (0.75, 0.9916581)]),
        ("spring 5 900 88", &[(0.1, 0.38343042), (0.25, 0.97610474), (0.3625, 1.065227), (0.5, 1.0272145), (0.75, 0.99590236)]),
    ];
    let played = |tracks: &[Track], enters: bool| -> [Option<String>; 2] {
        let Some((_, [start, seconds, ..], _)) = tracks.first() else { return [None, None] };
        let at = |moment: f64| pose_of(tracks, start + seconds * moment);
        let (from, to) = (at(0.), at(1.));
        let far = if enters { from } else { to };
        let told = |value: usize, name: String| {
            let by = to[value] - from[value];
            (by != 0.).then(|| {
                let near = if value == 1 || value == 2 { f64::max(0.006, 0.0725 / by.abs()) } else { 0.006 };
                let curve = curves.iter().find(|(_, points)| points.iter().all(|(moment, wanted)| ((at(*moment)[value] - from[value]) / by - wanted).abs() < near));
                format!("{name}{seconds:.2} {}", curve.map_or("none", |curve| curve.0))
            })
        };
        let slides = || (1..3).find_map(|value| told(value, format!("{:.0},{:.0} ", far[1] + 0., far[2] + 0.)));
        [told(0, format!("{:.2} ", far[0])).or_else(slides), told(3, String::new())]
    };
    let ease_in = r#".animation(duration: 0.35, curve: "easeIn")"#;
    let spring = ".animation(spring: 0.4, bounce: 0, delay: 0.1, duration: 0.45)";
    let fades = |name| [None, Some(name)];
    for (transition, animation, enters, leaves) in [
        ("none|none", "", [None, None], fades("0.20 easeInOut")),
        ("none|none", ease_in, [None, None], fades("0.35 easeIn")),
        ("fade|", "", fades("0.20 easeInOut"), [None, None]),
        ("fade|", ease_in, fades("0.35 easeIn"), [None, None]),
        ("fade|fade", spring, fades("0.45 easeInOut"), fades("0.45 easeInOut")),
        ("opacity/0.4|fade/0.3", ease_in, fades("0.40 easeInOut"), fades("0.30 easeInOut")),
        ("fade/0.4/spring|fade/0.4/spring", "", fades("0.40 easeInOut"), fades("0.40 easeInOut")),
        ("fade//spring|shrink@0.5//spring", ease_in, fades("0.35 easeIn"), [Some("0.50 0.35 easeIn"), Some("0.35 easeIn")]),
        ("springGrow/0.4/spring|springShrink/0.4/spring", "", [Some("0.20 0.40 spring 5 900 88"), Some("0.40 easeInOut")], [Some("0.20 0.40 spring 5 900 88"), Some("0.40 easeInOut")]),
        ("softGrow|softShrink", ease_in, [None, None], fades("0.30 easeIn")),
        ("shrink|softGrow", "", [None, None], fades("0.30 easeInOut")),
        ("pop|nativeSoftGrow@0.5", "", [None, None], fades("0.30 easeInOut")),
        ("grow@300/0.4/linear|shrink@-2/0.4/linear", "", [Some("100.00 0.40 linear"), Some("0.40 linear")], [Some("0.00 0.40 linear"), Some("0.40 linear")]),
        ("slideRight|slideBottomFade", "", [Some("50,0 0.20 easeInOut"), None], [Some("0,20 0.20 easeInOut"), Some("0.20 easeInOut")]),
        ("slideTopFade@9/0.4/spring|slideLeft@7/0.4/spring", "", [Some("0,-9 0.40 spring 3 1000 500"), Some("0.40 easeOut")], [Some("-7,0 0.40 spring 3 1000 500"), None]),
    ] {
        let view = format!(r#"if open {{ Media("m").frame(width: 50, height: 20).transition("{transition}"){animation}.id("view") }}"#);
        for controls in [false, true] {
            let id = test_page(&format!("state open = false\nZStack {{ {view} }}"));
            let first = slots(id, 0, controls);
            change(id, 1., true);
            let shown = slots(id, first.cursor, controls);
            assert_eq!(played(shown.enters.first().map_or(&[], |tracks| tracks), true), enters.map(|text| text.map(String::from)), "{transition} {animation}");
            change(id, 10., false);
            let gone = slots(id, shown.cursor, controls);
            assert_eq!(played(gone.removed.first().map_or(&[], |tracks| tracks), false), leaves.map(|text| text.map(String::from)), "{transition} {animation}");
            assert!(crate::free(id));
        }
        let mut stage = super::stage::Stage::ready(&format!(r#"state open = false
            ZStack {{ ScrollView {{ List {{ for row in [1, 2] key row {{ Text("row") }} }} }}.frame(width: 100, height: 50)
            {view} }}"#));
        stage.set("open", Input::Bool(true));
        stage.draw(1., &[]);
        let (at, key) = (stage.instance("view"), stage.identity("view"));
        assert_eq!(played(&entering(&stage, at).unwrap_or_default(), true), enters.map(|text| text.map(String::from)), "{transition} {animation} beside a list");
        stage.set("open", Input::Bool(false));
        stage.draw(10., &[]);
        assert_eq!(played(&exit_of(stage.id, key as i64), false), leaves.map(|text| text.map(String::from)), "{transition} {animation} beside a list");
    }
}

#[test]
fn a_hosted_view_whose_entrance_was_not_shown_leaves_from_its_place_or_with_the_view_above_it() {
    let media = r#"Media("m").frame(width: 50, height: 40).id("view")"#;
    let sides = r#".transition("slideLeft@40/0.4/linear+fade|slideRight@40/0.4/linear")"#;
    for (view, unseen) in [(format!("{media}{sides}"), 0.), (format!("ZStack {{ {media} }}{sides}"), -30.)] {
        for (entered, from) in [(true, -30.), (false, unseen)] {
            let mut stage = super::stage::Stage::ready(&format!("state open = false\nZStack {{ if open {{ {view} }} }}"));
            stage.set("open", Input::Bool(true));
            stage.draw(1., &[]);
            let (at, key) = (stage.instance("view"), stage.identity("view"));
            entering(&stage, at).unwrap();
            stage.set("open", Input::Bool(false));
            stage.draw(1.1, &[]);
            let gone = exit_after(stage.id, key as i64, entered);
            assert_eq!(pose_of(&gone, 1.1)[1].round(), from, "{view}");
            assert_eq!(pose_of(&gone, 1.5)[1].round(), 40., "{view}");
        }
    }
}

#[test]
fn a_view_exchanged_after_the_entrance_above_it_ended_is_at_its_place_at_once() {
    use super::motion_tests::{change_slot, test_page};
    for controls in [false, true] {
        let id = test_page(r#"state step = 0
            ZStack { for outer in [step > 0 ? 1 : 0] key outer { ZStack { for view in [step > 1 ? "b" : "a"] key view { Media(view).frame(width: 80, height: 40) } }.transition("slideBottom@30/0.2/linear|slideLeft@30/0.2/linear") } }"#);
        let mut cursor = slots(id, 0, controls).cursor;
        for (step, time, count) in [(1, 1., 1), (2, 2., 0)] {
            change_slot(id, time, Input::Int(step));
            let shown = slots(id, cursor, controls);
            assert_eq!(shown.enters.iter().filter(|tracks| !tracks.is_empty()).count(), count, "{controls} {step} {:?}", shown.enters);
            cursor = shown.cursor;
        }
        assert!(crate::free(id));
    }
}

#[test]
fn a_hosted_view_with_a_fixed_scale_follows_keyframes_like_the_drawn_view_beside_it() {
    use super::{host, motion_tests::{change, hosted, test_document, test_page}};
    let one = "x: on ? [0, 20] : []";
    let both = "scaleX: on ? [1, 2] : [], x: on ? [0, 20] : []";
    for ((scale, frames, around), right_to_left, page_scale) in [
        ("", both, ""),
        (".scale(2)", one, ""),
        (".scale(2)", "scaleX: on ? [1, 2] : []", ""),
        (".scale(2)", both, ""),
        (".scale(2)", "scale: on ? [1, 3] : [], y: on ? [8, 0] : []", ""),
        (".scale(2)", "rotation: on ? [0, 90] : [], x: on ? [0, 20] : []", ""),
        (".scale(2).anchor(.topLeading)", both, ".scale(0.5)"),
        ("", one, ".scale(0.5).anchor(.bottomTrailing)"),
        (".scale(x: 2, y: 3)", both, ""),
        (".scale(2)", one, ".scale(x: 0.5, y: 2)"),
        (".scale(2).offset(x: 6)", both, ""),
        (".offset(x: 6, y: 5)", "scale: on ? [1, 3] : [], x: on ? [0, 6] : []", ""),
        (".offset(x: 6)", "scale: on ? [1, 3] : []", ".offset(y: 9)"),
        (".offset(x: 6)", "opacity: on ? [1, 0.5] : []", ""),
        (".offset(x: 6)", "rotation: on ? [0, 90] : [], x: on ? [0, 6] : []", ""),
        ("", both, r#".offset(x: on ? 30 : 0).animation(duration: 0.4, curve: "linear")"#),
        (".scale(2)", both, r#".offset(x: on ? 30 : 0).animation(duration: 0.4, curve: "linear")"#),
        (".scale(0)", "scale: on ? [0.5, 1] : [], x: on ? [0, 20] : []", ""),
        (".scale(0.0000001)", "scale: on ? [0.5, 1] : [], x: on ? [0, 20] : []", ""),
    ].into_iter().flat_map(|row| [(row, false, ""), (row, true, ""), (row, false, ".scale(3)")]) {
        let keys = format!(r#"{scale}.keyframes({frames}, duration: 0.4, curve: "linear")"#);
        let boxed = |content: &str| format!("ZStack {{ ZStack {{ ZStack {{ {content} }}.frame(width: 40, height: 24){keys} }}.frame(width: 60, height: 40){around} }}{page_scale}");
        let source = format!(r#"state on = false
            ZStack(alignment: .topLeading) {{
                {}
                {}
            }}.fillWidth().fillHeight()"#, boxed(r#"Rect().fill("blue").frame(width: 40, height: 24).id("twin")"#), boxed(r#"Media("probe").frame(width: 40, height: 24)"#));
        let pages = [test_page(&source), hosted(host::tests::hosted_document(&test_document(&source), 1))];
        for page in pages {
            super::find::<super::PageHandle>(page).unwrap().lock().unwrap().as_mut().unwrap().surface.right_to_left = right_to_left;
            change(page, 0.5, false);
        }
        for time in [1., 1.1, 1.2, 1.3, 1.5] {
            for page in pages { change(page, time, true); }
            let ends = time == 1.5;
            if ends && scale.starts_with(".scale(0") { continue }
            for (page, query, controls) in [(pages[0], "mediaUpdates", true), (pages[0], "mediaSlots", false), (pages[1], "mediaSlots", false)] {
                if page == pages[1] && !ends { continue }
                assert_corners_near(played_corners(page, query, controls), drawn_twin_corners(page), &format!("{keys} {around} at {time}, {query}, {right_to_left}{page_scale}"));
            }
        }
        for page in pages { assert!(crate::free(page)); }
    }
}

#[test]
fn keyframes_scale_a_hosted_view_around_the_place_where_its_moving_box_comes_to_rest() {
    use super::{host, motion_tests::{change, hosted, test_document}};
    for scale in ["", ".scale(2)"] {
        let boxed = |content: &str| format!(r#"ZStack {{ Group {{ ZStack {{ {content} }}.frame(width: 60, height: 40){scale}.keyframes(scale: on ? [1, 3] : [], duration: 0.4, curve: "linear", copies: 2) }}.offset(x: 6) }}.frame(width: 80, height: 50).margin(leading: on ? 30 : 0).animation(duration: 0.4, curve: "linear")"#);
        let source = format!(r#"state on = false
            ZStack(alignment: .topLeading) {{
                {}
                {}
            }}.fillWidth().fillHeight()"#, boxed(r#"Rect().fill("blue").frame(width: 40, height: 24).id("twin")"#), boxed(r#"Media("probe").frame(width: 40, height: 24)"#));
        let page = hosted(host::tests::hosted_document(&test_document(&source), 1));
        change(page, 0.5, false);
        for time in [1., 1.1, 1.2, 1.5] {
            change(page, time, true);
            assert_corners_near(played_corners(page, "mediaUpdates", true), drawn_twin_corners(page), &format!("{scale} at {time}"));
        }
        assert!(crate::free(page));
    }
}

#[test]
fn keyframes_do_not_move_a_hosted_view_by_the_offset_that_its_host_animates() {
    use super::motion_tests::{change, test_page};
    let boxed = |content: &str| format!(r#"ZStack {{ {content} }}.frame(width: 60, height: 40).scale(2).keyframes(x: on ? [0, 20] : [], duration: 0.4, curve: "linear")"#);
    let page = test_page(&format!(r#"state on = false
        ZStack(alignment: .topLeading) {{
            {}
            {}
        }}.fillWidth().fillHeight()"#, boxed(r#"Rect().fill("blue").frame(width: 40, height: 24).offset(x: 30).id("twin")"#),
        boxed(r#"Media("probe").frame(width: 40, height: 24).offset(x: on ? 30 : 0).transition("none|none").animation(duration: 0.4, curve: "linear")"#)));
    change(page, 0.5, false);
    for time in [1., 1.2, 1.5] {
        change(page, time, true);
        assert_corners_near(played_corners(page, "mediaUpdates", true), drawn_twin_corners(page), &format!("at {time}"));
    }
    assert!(crate::free(page));
}

#[test]
fn a_hosted_view_that_does_not_follow_keeps_its_place_and_size_under_keyframes() {
    use super::{host, motion_tests::{change, hosted, test_document, test_page}};
    let identity = "1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0";
    let matrix = format!("matrix: on ? [[{identity}, 0, 0, 0, 1], [{identity}, 60, 0, 0, 1]] : []");
    for (own, rest) in [(".offset(x: 5, y: 5)", [45., 45., 20., 20.]), (".scale(2)", [30., 30., 40., 40.])] {
        for (frames, handed) in [("x: on ? [0, 60] : []", 0), ("x: on ? [0, 60] : [], scale: on ? [1, 3] : []", 0), ("x: on ? [0, 60] : [], opacity: on ? [1, 0.5] : []", 1), (&matrix, 0)] {
            let source = format!(r#"state on = false
                ZStack(alignment: .topLeading) {{
                    ZStack {{ Media("probe").frame(width: 20, height: 20){own} }}.frame(width: 100, height: 100).keyframes({frames}, duration: 2, curve: "linear")
                }}.fillWidth().fillHeight()"#);
            for (page, handed) in [(test_page(&source), 0), (hosted(host::tests::hosted_document(&test_document(&source), 1)), handed)] {
                let mut follows = false;
                for (time, on) in [(0.5, false), (1., true), (1.7, true), (2.9, true), (3.5, true)] {
                    change(page, time, on);
                    let label = format!("{own} {frames} at {time}");
                    let runs = (1. ..3.).contains(&time);
                    let slot = still_media(page);
                    assert_eq!([25, 33, 41, 49].map(|at| f64::from_le_bytes(slot[at..at + 8].try_into().unwrap())), rest, "{label}");
                    assert_eq!((slot[65], tracks_in(&slot).iter().map(|track| track.0).collect::<Vec<_>>()), (0, vec![9; if runs { handed } else { 0 }]), "{label}");
                    follows |= runs && queried_media(page, "mediaSlots", false) != slot;
                }
                assert!(follows, "{own} {frames}");
                assert!(crate::free(page));
            }
        }
    }
}

#[test]
fn a_hosted_view_that_does_not_follow_is_shown_whole_while_its_mask_moves() {
    use super::{host, motion_tests::{change, hosted, test_document}};
    let places = |slot: &[u8]| [25, 79].map(|at| std::array::from_fn::<_, 4, _>(|i| f64::from_le_bytes(slot[at + i * 8..][..8].try_into().unwrap())));
    for own in ["", ".offset(x: 5, y: 5)"] {
        let source = format!(r#"state on = false
            ZStack(alignment: .topLeading) {{
                Media("probe").frame(width: 100, height: 60){own}.keyframes(maskRect: on ? [[0, 0, 100, 20], [0, 0, 100, 40]] : [], duration: 0.4)
            }}.fillWidth().fillHeight()"#);
        let page = hosted(host::tests::hosted_document(&test_document(&source), 1));
        change(page, 0.5, false);
        change(page, 1., true);
        if own.is_empty() {
            let slot = still_media(page);
            assert!(tracks_in(&slot).is_empty());
            assert_eq!(places(&slot), [[0., 0., 100., 60.]; 2]);
        }
        change(page, 2., true);
        let slot = still_media(page);
        assert_eq!(places(&slot), places(&queried_media(page, "mediaSlots", false)), "{own}");
        assert_eq!(places(&slot)[1][3], 40., "{own}");
        assert!(crate::free(page));
    }
}

#[cfg(test)]
fn still_media(page: u64) -> Vec<u8> {
    let view = i64::from_le_bytes(queried_media(page, "mediaSlots", false)[25 - 20..33 - 20].try_into().unwrap());
    super::queries::query(page, &[Input::Text("mediaSlots"), Input::List(&[Input::Int(Kind::Media as i64)]), Input::Int(0), Input::Bool(false), Input::List(&[]),
        Input::Bool(false), Input::List(&[Input::Int(view)])]).unwrap()[20..].to_vec()
}

#[cfg(test)]
fn played_corners(id: u64, query: &str, controls: bool) -> [[f64; 2]; 4] {
    let slot = queried_media(id, query, controls);
    let float = |at: usize| f64::from_le_bytes(slot[at..at + 8].try_into().unwrap());
    let flags = slot[65];
    assert_eq!((flags & 1, &slot[66..74]), (0, &[0; 8][..]));
    let mut at = 74;
    let mut next = || { at += 8; float(at - 8) };
    let mut pose = Matrix::IDENTITY;
    if flags & 4 != 0 {
        let [x, y, across, down] = std::array::from_fn(|_| next());
        pose = Matrix([across, 0., 0., 0., 0., down, 0., 0., 0., 0., 1., 0., x, y, 0., 1.]);
    }
    if flags & 32 != 0 { pose = pose.concat(Matrix(std::array::from_fn(|_| next()))); }
    if flags & 64 != 0 { (next(), next()); }
    let scale = if flags & 128 != 0 { (next(), next()).1 } else { 1. };
    let [x, y, w, h] = [25, 33, 41, 49].map(float);
    project_corners([x + w * (1. - scale) * 0.5, y + h * (1. - scale) * 0.5, w * scale, h * scale], pose)
}

#[cfg(test)]
fn queried_media(id: u64, query: &str, controls: bool) -> Vec<u8> {
    let packet = super::queries::query(id, &[Input::Text(query), Input::List(&[Input::Int(Kind::Media as i64)]), Input::Int(0), Input::Bool(controls), Input::List(&[])]).unwrap();
    packet[20..].to_vec()
}

#[test]
fn huge_numbers_never_give_a_hosted_view_a_place_that_is_not_finite() {
    std::thread::Builder::new().stack_size(16 << 20).spawn(huge_numbers_stay_finite).unwrap().join().unwrap();
}

#[cfg(test)]
fn huge_numbers_stay_finite() {
    use super::{host, motion_tests::{change, hosted, test_document, test_page}};
    let inner = r#"Media("probe").frame(width: 40, height: 24)"#;
    let around = |times: usize, by: &str| (0..times).fold(inner.to_string(), |content, _| format!("ZStack {{ {content} }}{by}"));
    let keyed = |times, frames: &str| around(times, &format!(".keyframes({frames}, duration: 0.4)"));
    let still = "[1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]";
    let slides = around(3, r#".transition("slideRight@1e308/0.4|slideRight@1e308/0.4")"#);
    for (media, is_handed) in [
        (keyed(2, "scale: on ? [1, pow(10, 300)] : []"), true),
        (keyed(1, "scale: on ? [1, pow(10, 308)] : []"), true),
        (keyed(1, "x: on ? [0, pow(10, 308)] : []"), true),
        (keyed(2, "x: on ? [-pow(10, 308), pow(10, 308)] : []"), true),
        (keyed(2, "rotation: on ? [0, pow(10, 308)] : [], y: on ? [0, pow(10, 308)] : []"), true),
        (keyed(2, &format!("matrix: on ? [[pow(10, 300), 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1], {still}] : []")), true),
        (format!("{inner}.keyframes(maskRect: on ? [[-pow(10, 308), 0, pow(10, 308), 9], [pow(10, 308), 0, pow(10, 308), 20]] : [], duration: 0.4)"), false),
        (around(2, ".scale(pow(10, 300))"), false),
        (around(50, ".scale(pow(10, 7))"), false),
        (format!("ZStack {{ {} }}.scale(pow(10, 300))", keyed(1, "x: on ? [0, 20] : []")), true),
        ((0..25).fold(keyed(1, "x: on ? [0, 20] : []"), |content, _| format!("ZStack {{ {content} }}.scale(pow(10, 7))")), false),
        (format!("if on {{ {slides} }}"), false),
    ] {
        let source = format!("state on = false\nZStack(alignment: .topLeading) {{ {media} }}.fillWidth().fillHeight()");
        let pages = [test_page(&source), hosted(host::tests::hosted_document(&test_document(&source), 1))];
        for page in pages { change(page, 0.5, false); }
        let first = pages.map(|page| slots(page, 0, false).cursor);
        for page in pages { change(page, 1., true); }
        for (page, first) in pages.into_iter().zip(first) {
            for tracks in slots(page, first, false).enters { assert_finite(&tracks, &media); }
        }
        for time in [1., 1.2] {
            for page in pages { change(page, time, true); }
            for (page, query, controls) in [(pages[0], "mediaUpdates", true), (pages[0], "mediaSlots", false), (pages[1], "mediaSlots", false)] {
                let slot = queried_media(page, query, controls);
                let float = |at: usize| f64::from_le_bytes(slot[at..at + 8].try_into().unwrap());
                let tracks = tracks_in(&slot);
                assert_eq!(tracks.is_empty(), page == pages[0] || !is_handed, "{media}");
                assert_finite(&tracks, &media);
                assert!((0..5).all(|i| float(25 + i * 8).is_finite()), "{media} at {time}, {query}");
                if slot[65] & 1 == 0 && slot[70..74] == [0; 4] {
                    let corners = played_corners(page, query, controls);
                    assert!(corners.as_flattened().iter().all(|v| v.is_finite()), "{media} at {time}, {query}: {corners:?}");
                }
            }
            let mut held = Default::default();
            moving_tracks(pages[1], &mut held);
            for tracks in held.1.values() { assert_finite(tracks, &media); }
        }
        for page in pages { assert!(crate::free(page)); }
    }
}

#[cfg(test)]
#[track_caller]
fn assert_finite(tracks: &[Track], label: &str) {
    assert!(tracks.iter().all(|(_, span, rows)| span.iter().chain(rows.iter().flatten()).all(|v| v.is_finite())), "{label}: the tracks");
}

#[test]
fn a_hosted_view_is_hidden_where_the_drawn_view_is_too_large_to_be_drawn() {
    use super::motion_tests::{change, test_page};
    let keys = r#".keyframes(scale: on ? [1, pow(10, 300)] : [], duration: 0.4, curve: "linear")"#;
    let id = test_page(&format!(r#"state on = false
        ZStack(alignment: .topLeading) {{
            ZStack {{ Rect().fill("blue").frame(width: 40, height: 24).id("twin") }}{keys}
            ZStack {{ Media("probe").frame(width: 40, height: 24) }}{keys}
        }}.fillWidth().fillHeight()"#));
    change(id, 0.5, false);
    for (time, is_drawn) in [(1., true), (1.2, false)] {
        change(id, time, true);
        assert_eq!(super::with_page_snapshot(id, |page| !page.display.drawing().unwrap().commands.is_empty()), Some(is_drawn));
        let [first, .., last] = played_corners(id, "mediaUpdates", true);
        assert_eq!([last[0] - first[0], last[1] - first[1]], if is_drawn { [40., 24.] } else { [0., 0.] });
    }
    assert!(crate::free(id));
}

#[test]
fn a_hosted_view_keeps_step_with_a_scale_that_changes_smoothly() {
    use super::motion_tests::{change, test_page};
    for (inner, outer) in [
        ("", ".scale(on ? 0.5 : 1)"),
        ("", r#".opacity(on ? 0 : 1).scale(on ? 0.01 : 1).transition("softGrow@0.1/0.35")"#),
        ("", ".scale(on ? 0 : 1)"),
        ("", ".scale(on ? 0.5 : 1).offset(x: on ? 30 : 0)"),
        ("", ".scale(on ? 0.5 : 1).anchor(.topLeading)"),
        (".scale(on ? 1 : 0.5)", ".scale(on ? 0.5 : 1).offset(y: on ? 12 : 0)"),
        (".offset(x: on ? 8 : 0)", ".scale(on ? 0.5 : 1)"),
    ] {
        let smooth = |turn: &str| if turn.is_empty() { String::new() } else { format!(r#"{turn}.animation(duration: 0.4, curve: "linear")"#) };
        let (inner, outer) = (smooth(inner), smooth(outer));
        let twin = |content: &str| format!("ZStack(alignment: .topLeading) {{ ZStack {{ {content} }}.frame(width: 40, height: 24){inner} }}.frame(width: 100, height: 60){outer}");
        let id = test_page(&format!(
            "state on = false\nZStack(alignment: .topLeading) {{ {} {} }}.fillWidth().fillHeight()",
            twin(r#"Rect().fill("blue").frame(width: 40, height: 24).id("twin")"#),
            twin(r#"Media("probe").frame(width: 40, height: 24)"#),
        ));
        change(id, 0.5, false);
        for time in [1., 1.1, 1.2, 1.3] {
            change(id, time, true);
            assert_corners_near(played_corners(id, "mediaUpdates", true), drawn_twin_corners(id), &format!("{inner}{outer} at {time}"));
        }
        assert!(crate::free(id));
    }
}

#[cfg(test)]
mod cube_tests;
