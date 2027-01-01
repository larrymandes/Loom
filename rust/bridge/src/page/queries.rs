#[cfg(test)]
use super::{PageHandle, find};
use super::projection::{Projection, shared_key};
use super::{LivePage, Reason, flight_deck::{self, FlightDeck}, frame::Writer, host, input::integer, number, row_ways};
use loom_runtime::{controls::Point, display::{EmitterBudget, FoundMark}, layout::{drafts::{Draft, DraftField}, tree::Kind}, model::Frame, page::effects::{Flight, Options, Place, Plan}, session::Input};

use loom_motion::element_transition::Pose;
use loom_runtime::display::Affine;
use loom_runtime::hashing::Map;

struct PlacedAnchor {
    scroll: u32,
    shift: f64,
    row: Option<(u32, usize, f64)>,
    matched: bool,
    basis: Option<f64>,
}

impl PlacedAnchor {
    fn list(&mut self, tree: &loom_runtime::layout::tree::Tree, rows: u32, node: u32, table: Option<&loom_runtime::layout::rows::Rows>) {
        let Some((wanted, index, place)) = self.row else { return };
        if wanted != node { return }
        let Some(mut at) = tree.host(rows) else { return };
        if tree.n(at).kind == Kind::HList { return }
        let mut leading = tree.style(at).padding.top;
        while at != self.scroll {
            if matches!(tree.n(at).kind, Kind::Scroll | Kind::HScroll) { return }
            leading += tree.n(at).frame.y;
            let Some(parent) = tree.host(at) else { return };
            at = parent;
        }
        if self.matched {
            self.row = None;
            self.basis = None;
            return;
        }
        self.matched = true;
        if let Some(table) = table && index <= table.offsets.len() {
            self.basis = Some(leading + table.offsets.get(index).copied().unwrap_or(table.total) - place);
        }
    }
}

#[derive(Clone)]
struct Picture {
    name: std::sync::Arc<str>,
    place: Affine,
    size: [f64; 2],
    opacity: f64,
    projected: bool,
    hidden: bool,
    blurred: bool,
}

impl Picture {
    fn write(&self, w: &mut Writer, by: Affine, alpha: f64) -> Option<()> {
        let t = self.place.then(by);
        w.string(&self.name)?;
        w.floats(&[t.a, t.b, t.c, t.d, t.tx, t.ty, self.size[0], self.size[1], self.opacity * alpha])?;
        w.byte(self.projected.into())
    }
}

#[derive(Default)]
pub(super) struct Art {
    held: Map<u64, (Option<Pose>, Vec<(Picture, Option<u32>)>, bool)>,
}

impl Art {
    fn write(&mut self, s: loom_runtime::page::Snapshot<'_, '_>, w: &mut Writer, soft_only: bool) -> Option<()> {
        use loom_runtime::display::{Effect, Step};
        let scene = s.display.drawing()?;
        let paint = loom_render::page_paint::PagePaint::new(s.session);
        let mut pictures = Vec::new();
        let mut flips = scene.swaps().iter().filter(|swap| swap.motion.is_some_and(|motion| {
            motion.movement == loom_render::drawing::SwapMove::Flip && motion.progress >= 0.5
        })).peekable();
        let mut flip_end = 0;
        let mut blur_end = 0;
        let mut checked = 0;
        let wanted = |kind| matches!(kind, Kind::Media | Kind::Image);
        paint.visit_controls(s.layout, scene, true, wanted, |index, kind, layer, t, opacity, hidden, projected| {
            if soft_only && !s.allows_picture(Some(layer.instance as usize), true) { return Ok(()) }
            if loom_runtime::controls::field_capture::protected_ancestor(s.session, layer.instance as usize) { return Ok(()) }
            let name = match kind {
                Kind::Image => Some(paint.shown_image_name(s.layout, &layer)?),
                _ => paint.media_slot(&layer)?.map(|slot| slot.source),
            };
            if let Some(name) = name {
                let f = if kind == Kind::Media {
                    loom_render::page_paint::PagePaint::media_geometry(s.layout, &layer)?.0
                } else {
                    layer.frame
                };
                let (tx, ty) = t.apply(f.x, f.y);
                let place = Affine { a: t.a, b: t.b, c: t.c, d: t.d, tx, ty };
                while let Some(swap) = flips.next_if(|swap| swap.range.start as usize <= index) {
                    flip_end = flip_end.max(swap.range.start as usize + swap.range.count as usize);
                }
                for command in &scene.commands[checked..index] {
                    if let Step::Group { effect: Effect::Blur(radius), end } = command.step && radius > 0. {
                        blur_end = blur_end.max(end as usize);
                    }
                }
                checked = index;
                let blurred = index < blur_end;
                pictures.push((index, Picture { name: name.as_ref().into(), place, size: [f.width, f.height], opacity, projected: projected || index < flip_end, hidden, blurred }));
            }
            Ok(())
        }).ok()?;
        let mut exits: Vec<_> = scene.exits.samples.iter().map(|sample| (sample.painted_at(&scene.commands), sample)).collect();
        exits.sort_by_key(|exit| exit.0);
        let mut active = Map::default();
        let mut next = pictures.iter().peekable();
        let identity = Affine::moved(0., 0.);
        for (at, sample) in exits {
            while next.peek().is_some_and(|(index, _)| *index < at) {
                let picture = &next.next()?.1;
                if !picture.hidden && (!soft_only || picture.blurred) { picture.write(w, identity, 1.)?; }
            }
            if let Some(held) = self.held.get(&sample.id) {
                if soft_only && !held.2 { continue; }
                let (pose, by) = sample.since(held.0);
                for (picture, child) in &held.1 {
                    if soft_only && !picture.blurred && pose.blur_radius <= 0. { continue; }
                    if child.is_some_and(|part| scene.exits.skipped.contains(&(sample.id, part))) { continue; }
                    let [width, height] = picture.size;
                    let bounds = picture.place.then(by).bounds(Frame { x: 0., y: 0., width, height });
                    if bounds.x < s.viewport.width && bounds.y < s.viewport.height && bounds.x + bounds.width > 0. && bounds.y + bounds.height > 0. {
                        picture.write(w, by, pose.opacity)?;
                    }
                }
                if !soft_only { active.insert(sample.id, held.clone()); }
            }
        }
        for (_, picture) in next { if !picture.hidden && (!soft_only || picture.blurred) { picture.write(w, identity, 1.)?; } }
        if soft_only { return Some(()); }
        for source in &scene.exits.sources {
            let start = pictures.partition_point(|(index, _)| *index < source.start);
            let end = pictures.partition_point(|(index, _)| *index < source.end);
            if start < end {
                let group = pictures[start..end].iter().map(|(index, picture)| {
                    let matched = source.matched.iter().find(|(range, _)| range.contains(index));
                    let child = matched.map(|(_, child)| *child).or_else(|| {
                        source.lifted.iter().map(|lift| &scene.exits.sources[lift.index])
                            .find(|view| (view.start..view.end).contains(index)).map(|view| view.element)
                    });
                    (picture.clone(), child)
                }).collect();
                let allowed = s.layout.instance(source.element).is_some_and(|at| s.allows_picture(Some(at as usize), true));
                active.insert(source.id, (source.entered, group, allowed));
            }
        }
        self.held = active;
        Some(())
    }
}

const SHOWN_RECTS: usize = 32;

pub(super) struct ShownRect {
    name: String,
    skips_hidden: bool,
    id: loom_runtime::identity::InstanceId,
    frame: Frame,
}

impl ShownRect {
    pub(super) fn follow(&mut self, page: &mut loom_runtime::page::Page<'_>) -> Option<()> {
        let snapshot = page.snapshot().ok()?;
        let [Some(at), None] = snapshot.layout.unique_instance(snapshot.session, &self.name, None).ok()? else { return None };
        if snapshot.session.instances().get(at as usize)?.identity != self.id { return None }
        if self.skips_hidden && is_hidden(page, at)? { return None }
        self.frame = page.scroll_frame(at, None).ok()??;
        Some(())
    }
}

fn is_hidden(page: &loom_runtime::page::Page<'_>, at: u32) -> Option<bool> {
    let layout = page.snapshot().ok()?.layout;
    Some(layout.layout.tree.style(layout.element(at as usize)?).has(loom_runtime::layout::style::flag::HIDDEN))
}

fn unique(snapshot: &loom_runtime::page::Snapshot<'_, '_>, name: &str, root: Option<u32>, reason: &mut Reason) -> Option<u32> {
    unique_match(snapshot.layout.unique_instance(snapshot.session, name, root).ok()?, reason)
}

fn unique_match(matches: [Option<u32>; 2], reason: &mut Reason) -> Option<u32> {
    match matches {
        [Some(at), None] => Some(at),
        [None, _] => { *reason = Reason::Absent; None }
        _ => { *reason = Reason::Ambiguous; None }
    }
}

fn awaits_frame(presented: Option<u64>, revision: u64, scroll: Input<'_>) -> bool {
    presented.is_none() || presented != Some(revision) && !matches!(scroll, Input::Null)
}

pub(super) fn row_scope(snapshot: &loom_runtime::page::Snapshot<'_, '_>, id: u64, scope: Input<'_>, reason: &mut Reason) -> Option<Option<u32>> {
    match scope {
        Input::Null => Some(None),
        Input::Text(name) if !name.is_empty() => unique(snapshot, name, None, reason).map(Some),
        Input::List([generation, revision, Input::Int(identity)]) => {
            *reason = Reason::Stale;
            if integer::<u64>(*generation)? != id || integer::<u64>(*revision)? != snapshot.revision { return None }
            snapshot.layout.mounted_instance(loom_runtime::identity::InstanceId(*identity as u64)).map(Some)
        }
        _ => None,
    }
}

fn mounted_row(snapshot: &loom_runtime::page::Snapshot<'_, '_>, scope: Option<u32>, key: Input<'_>, reason: &mut Reason, placed: impl Fn(u32) -> Option<u32>) -> Option<u32> {
    let layout = snapshot.layout;
    let root = match scope { Some(at) => Some(layout.element(at as usize)?), None => None };
    let mut row = None;
    *reason = Reason::Absent;
    snapshot.session.mounted_rows(key, |parent, at| {
        let Some(list) = placed(parent).and_then(|at| layout.element(at as usize)) else { return true };
        if !layout.layout.tree.is_lazy(list) || !layout.layout.tree.is_live(list) || root.is_some_and(|root| root != list && !layout.is_inside(list, root)) { return true }
        if row.is_some() { *reason = Reason::Ambiguous; row = None; return false }
        row = Some(at);
        true
    }).ok()?;
    row
}

fn row_part(snapshot: &loom_runtime::page::Snapshot<'_, '_>, scope: Option<u32>, key: Input<'_>, name: &str, reason: &mut Reason) -> Option<u32> {
    let row = mounted_row(snapshot, scope, key, reason, Some)?;
    unique(snapshot, name, Some(row), reason)
}

fn keyboard_row(snapshot: &loom_runtime::page::Snapshot<'_, '_>, scroll: u32, name: &str, reason: &mut Reason) -> Option<u32> {
    let placed = |at| snapshot.layout.laid_instance(snapshot.session, at);
    let row = mounted_row(snapshot, Some(scroll), Input::Text(name), reason, placed)?;
    let matches = snapshot.layout.unique_row_part(snapshot.session, name, row).ok()?;
    placed(unique_match(matches, reason)?)
}

fn row_details(page: &mut loom_runtime::page::Page<'_>, at: u32, slide: Option<loom_runtime::page::Scroll>, request: Input<'_>, w: &mut Writer, reason: &mut Reason) -> Option<()> {
    let mut target = at;
    match request {
        Input::Text("frames") | Input::List([_, _]) => {
            let point = match request {
                Input::List([x, y]) => Some(Point { x: number(*x)?, y: number(*y)? }),
                _ => None,
            };
            let snapshot = page.snapshot().ok()?;
            let mut candidates = Vec::new();
            for (index, item) in snapshot.session.instances().iter().enumerate().skip(at as usize + 1) {
                if item.parent.is_none_or(|parent| parent < at) { break }
                let Some(e) = snapshot.layout.element(index) else { continue };
                if !snapshot.layout.layout.tree.is_live(e) || snapshot.layout.is_hidden(e) { continue }
                let id = if point.is_some() {
                    use loom_runtime::model::Value;
                    let scale = item.properties.slice(snapshot.session.properties())?.iter().rev().find(|p| p.key == 81);
                    if !matches!(scale.map(|p| p.value), Some(Value::Double(v)) if v != 1.)
                        && !matches!(scale.map(|p| p.value), Some(Value::Int(v)) if v != 1) { continue }
                    String::new()
                } else {
                    let name = snapshot.layout.id(snapshot.session, e);
                    if name.is_empty() { continue }
                    name
                };
                candidates.push((index as u32, id));
            }
            if let Some(point) = point {
                *reason = Reason::Absent;
                target = candidates.into_iter().rev().find_map(|(index, _)| {
                    let rect = page.visible_frame(index, slide, None).ok()??;
                    (point.x >= rect.x && point.x < rect.x + rect.width && point.y >= rect.y && point.y < rect.y + rect.height).then_some(index)
                })?;
            } else {
                w.count(candidates.len())?;
                for (index, name) in candidates {
                    let frame = page.scroll_frame(index, slide).ok()??;
                    w.string(&name)?;
                    w.floats(&[frame.x, frame.y, frame.width, frame.height])?;
                }
                return Some(())
            }
        }
        Input::Text("target" | "part" | "inspect") => {}
        _ => return None,
    }
    let frame = page.scroll_frame(target, slide).ok()??;
    let snapshot = page.snapshot().ok()?;
    let item = snapshot.session.instances().get(target as usize)?;
    w.u64(snapshot.revision)?;
    w.u64(item.identity.0)?;
    w.u32(item.node.0)?;
    w.floats(&[frame.x, frame.y, frame.width, frame.height])?;
    if matches!(request, Input::Text("inspect")) {
        return write_row_tree(snapshot.session, snapshot.layout, target, w);
    }
    w.count(0)?;
    if matches!(request, Input::Text("target")) {
        let name = item.properties.slice(snapshot.session.properties())?.iter().rev().find(|p| p.key == 48)?;
        w.byte(item.kind)?;
        w.count(1)?;
        w.put(&name.key.to_le_bytes())?;
        return w.value(snapshot.session.values(), name.value, 0);
    }
    host::append_target(snapshot.session, target, &mut w.0)
}

fn slide(scroll: Input<'_>, distance: Input<'_>) -> Option<Option<loom_runtime::page::Scroll>> {
    Some(super::interaction::slide(scroll, distance)?.map(|(instance, distance)| loom_runtime::page::Scroll { instance, distance }))
}

fn hosted_editor(kind: u8) -> bool {
    Kind::from_code(kind).is_some_and(Kind::is_input)
}

fn recited_words(items: &[Input<'_>]) -> Option<Vec<u32>> {
    match items {
        [] => Some(Vec::new()),
        [Input::Text(nonce), rest @ ..] => {
            let nonce: u64 = nonce.parse().ok()?;
            let mut words = Vec::with_capacity(rest.len() + 2);
            words.push((nonce >> 32) as u32);
            words.push(nonce as u32);
            for &item in rest { words.push(integer(item)?); }
            Some(words)
        }
        _ => items.iter().map(|&item| integer(item)).collect(),
    }
}

#[cfg(test)]
pub(crate) fn query(id: u64, request: &[Input<'_>]) -> Option<Vec<u8>> {
    let handle = find::<PageHandle>(id)?;
    let mut guard = handle.try_lock().ok()?;
    answer(id, guard.as_mut()?, request, &mut Reason::Invalid)
}

fn mark_boxes(boxes: &[Input<'_>]) -> Option<Vec<loom_runtime::model::Frame>> {
    boxes.iter().map(|item| {
        let &Input::List(&[x, y, width, height]) = item else { return None };
        let (x, y, width, height) = (number(x)?, number(y)?, number(width)?, number(height)?);
        ([x, y, width, height].into_iter().all(f64::is_finite) && width >= 0. && height >= 0.)
            .then_some(loom_runtime::model::Frame { x, y, width, height })
    }).collect()
}

fn effect_rect(id: u64, live: &mut LivePage, place: Input<'_>, reason: &mut Reason) -> Option<Frame> {
    let name = match Place::from_host(place) {
        Place::Named(name) if !name.is_empty() => name,
        Place::Rect(rect) => return Some(rect),
        _ => return None,
    };
    let reply = answer(id, live, &[Input::Text("rect"), Input::Text(&name), Input::Bool(true), Input::Null, Input::Double(0.)], reason)?;
    let (sides, _) = reply.as_chunks::<8>();
    let &[x, y, width, height] = sides else { return None };
    let [x, y, width, height] = [x, y, width, height].map(f64::from_le_bytes);
    Some(Frame { x, y, width, height })
}

fn effect_plan(plan: Plan) -> Option<Vec<u8>> {
    let mut w = Writer(Vec::new());
    w.floats(&[plan.frame.x, plan.frame.y, plan.frame.width, plan.frame.height, plan.duration])?;
    if let Some(Flight { from, to, elevation, scale }) = plan.flight {
        w.floats(&[from[0], from[1], to[0], to[1], elevation, scale])?;
    }
    Some(w.0)
}

pub(super) fn answer(id: u64, live: &mut LivePage, request: &[Input<'_>], reason: &mut Reason) -> Option<Vec<u8>> {
    if live.display_link {
        match request {
            [Input::Text("linkFrame"), Input::Int(revision), instance, from, to] => {
                let snap = live.page.snapshot().ok()?;
                if snap.revision != *revision as u64 { return None }
                let instance = integer(*instance)?;
                let spot = snap.layout.text_spot(snap.session, instance, Point::default()).ok()??;
                let rows = super::interaction::measured_rows(&snap, &live.metrics, instance, spot.inner, &spot.text, None)?;
                let part = rows.frame(integer(*from)?..integer(*to)?, false);
                let mut w = Writer(Vec::new());
                w.floats(&[part.x, part.y, part.width, part.height])?;
                return Some(w.0);
            }
            [Input::Text("selectionMenu")] => return live.selection_menu(),
            [Input::Text("textMenuAt"), x, y, look @ ..] => return live.text_menu(Point { x: number(*x)?, y: number(*y)? }, !look.is_empty()),
            _ => {}
        }
    }
    if let [Input::Text("markText"), way, Input::List(ask)] = request {
        return live.select_at(*way, ask);
    }
    if let [Input::Text("textAt"), way, x, y] = request {
        return live.text_at(*way, *x, *y);
    }
    if let [Input::Text("textMenu"), args @ .., way @ Input::List(_)] = request {
        return live.menu_on(*way, args);
    }
    match request {
        [Input::Text("selectionCopy"), args @ ..] => return live.selection_copy(args),
        [Input::Text("selectionKey"), Input::Bool(right)] => return live.step_selection(*right).map(|()| vec![1]),
        [Input::Text("markText")] => {
            live.clear_mark();
            return Some(vec![1]);
        }
        [Input::Text("markText"), way, from, to, color, boxes @ ..] => {
            let rects = match boxes {
                [] => Vec::new(),
                [Input::List(boxes)] if boxes.len() <= 4096 => mark_boxes(boxes)?,
                _ => return None,
            };
            let mark = loom_runtime::layout::page::MarkedText { from: integer(*from)?, to: integer(*to)?, color: integer(*color)?, stamp: 0 };
            match row_ways::rows(&live.page, &[*way])?.pop()? {
                Some(id) => live.mark_asked(id, mark, rects)?,
                None => live.clear_mark(),
            }
            return Some(vec![1]);
        }
        _ => {}
    }
    if let [Input::Text("editing"), args @ ..] = request {
        return super::interaction::editing(id, live, args, reason);
    }
    if let [Input::Text(name), args @ ..] = request
        && name.starts_with("find")
        && let Some(found) = live.find(name, args)
    {
        return found;
    }
    if let Some(answer) = super::text_menu::answer(request) {
        return answer;
    }
    if let [Input::Text("runningGlide")] = request {
        let mut w = Writer(Vec::new());
        if let Some(scroll) = live.page.running_glide() {
            w.u64(scroll.0)?;
        }
        return Some(w.0);
    }
    if let [Input::Text("glideOwner")] = request {
        let mut w = Writer(Vec::new());
        if let Some((owner, at)) = live.page.glide_owner() {
            w.u64(owner.0)?;
            w.u32(at)?;
        }
        return Some(w.0);
    }
    if let [Input::Text("movingParts"), Input::List(ways)] = request {
        let mut w = Writer(Vec::with_capacity(ways.len()));
        for part in row_ways::rows(&live.page, ways)? {
            w.byte(part.is_some_and(|id| live.page.moves_itself(id)).into())?;
        }
        return Some(w.0);
    }
    if let [Input::Text("advanceScrolls"), now, Input::Bool(reduces_motion), ref owner] = *request {
        let time = number(now).filter(|t| t.is_finite())?;
        let owner = match owner {
            Input::Int(id) => Some(loom_runtime::identity::InstanceId(*id as u64)),
            Input::Null => None,
            _ => return None,
        };
        let (moves, jumped) = live.page.advance_host_scrolls(&mut live.metrics, time, reduces_motion, owner).ok()?;
        return Some(vec![u8::from(moves), u8::from(jumped)]);
    }
    if let [Input::Text("scrollFlight"), Input::Int(owner), Input::List(jump)] = *request {
        return super::navigation::fly(id, &mut live.page, loom_runtime::identity::InstanceId(owner as u64), jump);
    }
    if let [Input::Text("scrollFlight"), Input::Int(owner), ref rest @ ..] = *request {
        let id = loom_runtime::identity::InstanceId(owner as u64);
        match rest {
            [Input::Bool(keyed)] => live.page.interrupt_scroll(id, *keyed)?,
            [step, Input::Bool(glides)] => live.page.scroll_by_key(id, number(*step)?, *glides)?,
            _ => return None,
        }
        return Some(Vec::new());
    }
    if let [Input::Text("scrollOffsets"), owner] = *request {
        let id = match owner {
            Input::Int(id) => loom_runtime::identity::InstanceId(id as u64),
            Input::List(_) => row_ways::rows(&live.page, &[owner])?.pop()??,
            _ => return None,
        };
        let (shown, goal) = live.page.scroll_offsets(id)?;
        let mut w = Writer(Vec::new());
        w.floats(&[shown.x, shown.y])?;
        if let Some((goal, end)) = live.page.scroll_landing(id) {
            w.floats(&[goal, end])?;
        } else if let Some(y) = goal {
            w.floats(&[y])?;
        }
        return Some(w.0);
    }
    if let [Input::Text("scrollJump"), args @ ..] = request {
        return super::navigation::query(id, &mut live.page, args);
    }
    if let [Input::Text("effectPlay"), target, options, Input::Bool(right_to_left)] = *request {
        let target = effect_rect(id, live, target, reason)?;
        return effect_plan(Plan::play(target, &Options::from_host(options)?, right_to_left)?);
    }
    if let [Input::Text("effectFly"), start, target, options] = *request {
        let (start, target) = (effect_rect(id, live, start, reason)?, effect_rect(id, live, target, reason)?);
        return effect_plan(Plan::fly(start, target, &Options::from_host(options)?)?);
    }
    if let [Input::Text("scope"), args @ ..] = request {
        let snapshot = live.page.snapshot().ok()?;
        let revision = snapshot.revision;
        let mut out = live.stamp(id, revision);
        if let [Input::Bool(true)] = args {
            if Some(revision) != live.presented { *reason = Reason::Pending; return None }
            return Some(out.0);
        }
        if args.is_empty() { return Some(out.0) }
        let &[generation, expected, parent, name] = args else { return None };
        let generation = integer::<u64>(generation)?;
        let expected = integer::<u64>(expected)?;
        let parent = match parent {
            Input::Null => None,
            Input::Int(raw) => Some(loom_runtime::identity::InstanceId(raw as u64)),
            _ => return None,
        };
        if generation != id || expected != revision { *reason = Reason::Stale; return None }
        let root = if let Some(parent) = parent {
            *reason = Reason::Stale;
            Some(snapshot.layout.mounted_instance(parent)?)
        } else { None };
        let at = match name {
            Input::Text(name) if !name.is_empty() => {
                *reason = Reason::Unavailable;
                unique(&snapshot, name, root, reason)?
            }
            Input::Null if root.is_some() => root?,
            _ => { *reason = Reason::Invalid; return None }
        };
        out.u64(snapshot.session.instances().get(at as usize)?.identity.0)?;
        out.u32(at)?;
        return Some(out.0);
    }
    if let [Input::Text("pageSpell"), Input::Int(speller), Input::Int(revision), Input::Bool(waits), Input::Bool(focused), offset] = *request {
        let lookup = match offset {
            Input::Null => None,
            _ => Some(integer::<usize>(offset)?),
        };
        let speller = super::find::<loom_spelling::Speller>(speller as u64)?;
        let _fonts = live.library.lend_fonts();
        let result = live.spell(&speller, usize::try_from(revision).ok()?, waits, focused, lookup)?;
        let mut w = Writer(Vec::new());
        result.write(&mut w)?;
        return Some(w.0);
    }
    if let [Input::Text("pageSpell"), Input::Null, Input::Int(revision), Input::Bool(focused), ref answer @ ..] = *request {
        let (stamp, ranges) = match *answer {
            [] => (None, Vec::new()),
            [Input::Int(stamp), Input::List(ends)] => {
                let ends = ends.iter().map(|&end| integer::<usize>(end)).collect::<Option<Vec<_>>>()?;
                (Some(stamp as u64), ends.as_chunks::<2>().0.iter().map(|&[start, end]| start..end).collect())
            }
            _ => return None,
        };
        let _fonts = live.library.lend_fonts();
        let mut host = super::spelling::Checker::Host { answer: stamp.map(|stamp| (stamp, &ranges[..])), asked: None };
        let changed = live.turn_spelling(usize::try_from(revision).ok()?, focused, &mut host)?.changed;
        let mut w = Writer(Vec::new());
        w.byte(changed.into())?;
        if let super::spelling::Checker::Host { asked: Some(asked), .. } = host {
            w.u64(asked.stamp)?;
            w.u64(asked.start as u64)?;
            w.string(&asked.text)?;
        }
        return Some(w.0);
    }
    if let [Input::Text("accessIn"), Input::Bool(sensitive), x, y, width, height, Input::List(recited)] = *request {
        let area = Frame { x: number(x)?, y: number(y)?, width: number(width)?, height: number(height)? };
        let words = recited_words(recited)?;
        return super::accessibility_in_live(live, sensitive, area, &words);
    }
    if let [Input::Text("speech"), Input::Int(frame), time, Input::Bool(is_covered)] = *request {
        let said = live.page.asked_speech(u32::try_from(frame).ok()?, number(time)?, is_covered).ok()?;
        return super::frame::speech(&said);
    }
    if let [Input::Text("accessTree"), Input::Bool(sensitive), bx, by, bw, bh, shown_slide, slide, px, py, focus, Input::List(recited), shown] = *request {
        let surface = super::SpokenSurface {
            bounds: crate::scroll::ControlRect { x: number(bx)?, y: number(by)?, width: number(bw)?, height: number(bh)? },
            shown: number(shown_slide)?,
            slide: match slide { Input::Null => u32::MAX, _ => integer(slide)? },
        };
        let coord = |v| match v { Input::Null => Some(f64::NAN), _ => number(v) };
        let focus = match focus { Input::Null => u64::MAX, Input::Int(raw) => raw as u64, _ => return None };
        let words = recited_words(recited)?;
        let texts = super::shown_texts(shown)?;
        return super::recited_tree_live(live, sensitive, surface, coord(px)?, coord(py)?, focus, &words, texts);
    }
    if matches!(request.first(), Some(Input::Text("hitIDs" | "hitRows" | "hitTargets" | "hitDrag" | "hitStrip" | "hitPager" | "hitPress" | "hitPressOrTap" | "control" | "takesClick" | "tap" | "menu" | "menuText" | "inlineAction" | "concealed" | "fieldAt" | "fieldTakesPress" | "textDrop" | "tokenAt" | "wheelTargets" | "hostTargets" | "horizontalSwipe" | "cursor" | "pointer" | "text"))) {
        live.page.follow_session(live.surface, &mut live.metrics).ok()?;
    }
    let page = &mut live.page;
    if !matches!(request.first(), Some(Input::Text("popoverAnchor" | "pageMenu" | "menuRows" | "menuGrowth" | "motionRow" | "renderedRows" | "keyboardRow" | "frame" | "revision" | "rowHandles" | "namedLayer" | "pinRows" | "heldRow" | "scrollView" | "scrollInstance" | "scrollFrame" | "scrollEnqueue" | "segmentTurn" | "revealLocation" | "revealReady" | "wheelHandler" | "swipeHandler" | "pinchHandler" | "wheelBlocked" | "wheelHit" | "measure" | "measureHost" | "offscreen" | "physicsBudget")))
        && let Some(end) = page.motion_end()
        && let Ok(time) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        && time.as_secs_f64() >= live.surface.now
        && (time.as_secs_f64() <= end || matches!(request.first(), Some(Input::Text("rect"))))
    {
        page.sample_motion(time.as_secs_f64());
    }
    let mut w = Writer(Vec::new());
    match *request {
        [Input::Text("protectedAccess"), x, y, width, height] => {
            use super::interaction::scalar;
            struct Protected;
            impl loom_runtime::access::AccessHost for Protected {
                fn hides_text(&self) -> bool { true }
            }
            let area = Frame { x: scalar(x)?, y: scalar(y)?, width: scalar(width)?, height: scalar(height)? };
            page.ensure_display().ok()?;
            let rows = page.told(&Protected, area, &mut live.metrics).ok()??;
            return super::frame::told(&rows, &[], page.snapshot().ok()?, true, &mut Vec::new());
        }
        [Input::Text("hostedAccess"), Input::List(parts)] => {
            use loom_runtime::access::{Allowed, HostedPart, HostedValue, ToldRole};
            for part in parts {
                let &Input::List(&[role, view_role, Input::Bool(is_secret), Input::Bool(is_enabled), Input::Int(offers), Input::Text(label), value]) = part else { return None };
                let told = HostedPart {
                    role: match role { Input::Null => None, Input::Text(name) => Some(name), _ => return None },
                    view_role: match view_role { Input::Null => None, Input::Int(code) => ToldRole::coded(u32::try_from(code).ok()?), _ => return None },
                    is_secret,
                    is_enabled,
                    offers: Allowed(u32::try_from(offers).ok()?),
                    label,
                    value: match value {
                        Input::Null => HostedValue::Nothing,
                        Input::Bool(on) => HostedValue::State(on),
                        Input::Int(n) => HostedValue::Number(n),
                        Input::Text(text) => HostedValue::Text(text),
                        _ => return None,
                    },
                }.told();
                w.u32(told.role as u32)?;
                w.u32(told.allowed.0)?;
                w.byte(told.on.map_or(0, |on| 1 + u8::from(on)))?;
                w.string(&told.label)?;
                w.string(&told.value)?;
            }
        }
        [Input::Text("keepViewSize"), width, height] => {
            use super::interaction::scalar;
            let size = loom_runtime::layout::box_model::Size { width: scalar(width)?, height: scalar(height)? };
            if size.width < 0. || size.height < 0. { return None }
            page.keep_view_size(size);
            w.byte(1)?;
        }
        [Input::Text("timerWall"), wall, ref hosts @ ..] => {
            let roots = match hosts {
                [] => None,
                [Input::List(ids)] => Some(ids.iter().map(|id| match *id {
                    Input::Int(raw) => Some(loom_runtime::identity::InstanceId(raw as u64)),
                    _ => None,
                }).collect::<Option<Vec<_>>>()?),
                _ => return None,
            };
            page.set_host_timer_wall(number(wall)?, roots);
            w.byte(1)?;
        }
        [Input::Text("revision")] => w.u64(page.snapshot().ok()?.revision)?,
        [Input::Text("captureAllowed"), Input::Text(name), Input::Bool(subtree)] => {
            let s = page.snapshot().ok()?;
            if Some(s.revision) != live.presented { *reason = Reason::Pending; return None }
            let at = if name.is_empty() { None } else { Some(unique(&s, name, None, reason)? as usize) };
            w.byte(u8::from(s.allows_picture(at, subtree)))?;
        }
        [Input::Text("effectClockCount")] => w.count(page.snapshot().ok()?.display.drawing()?.effect_clock_count())?,
        [Input::Text("pathCommands"), Input::Text(name)] => {
            use loom_render::list::{Command, PathStyle};
            use loom_runtime::display::{Scene, Step};
            let s = page.snapshot().ok()?;
            let at = unique(&s, name, None, reason)?;
            if loom_runtime::controls::field_capture::protected_ancestor(s.session, at as usize) { return None; }
            let scene = s.display.drawing()?;
            let source = scene.commands.iter().find(|c| c.instance == at && matches!(c.step, Step::Path { .. }))?;
            let mut command = *source;
            let Step::Path { path, frame, .. } = &mut command.step else { return None };
            let mut sample = Scene::default();
            let outline = scene.paths.get(*path as usize)?;
            outline.text()?;
            sample.paths.push(outline.clone());
            sample.dashes.clone_from(&scene.dashes);
            *path = 0;
            let viewport = *frame;
            sample.commands.push(command);
            let drawing = loom_render::scene_drawing::SceneDrawing::new(&sample, viewport, &(), &Default::default()).ok()?;
            let list = drawing.list();
            let mut ids = [0; 2];
            for &item in list.commands {
                if let Command::Path(index) = item {
                    let style = list.paths.get(index as usize)?.style;
                    ids[usize::from(matches!(style, PathStyle::Stroke { .. }))] = index as usize + 1;
                }
            }
            w.count(ids[0])?;
            w.count(ids[1])?;
        }
        [Input::Text("shaderSeconds"), Input::Text(name)] => {
            let s = page.snapshot().ok()?;
            let at = unique(&s, name, None, reason)?;
            if loom_runtime::controls::field_capture::protected_ancestor(s.session, at as usize) { return None; }
            let scene = s.display.drawing()?;
            let shader = scene.commands.iter().find_map(|command| match command.step {
                loom_runtime::display::Step::Shader { shader, .. } if command.instance == at => scene.shaders.get(shader as usize),
                _ => None,
            })?;
            w.floats(&[f64::from(shader.seconds)])?;
        }
        [Input::Text("presentedArt")] => live.art.write(page.snapshot().ok()?, &mut w, false)?,
        [Input::Text("blurredArt")] => live.art.write(page.snapshot().ok()?, &mut w, true)?,
        [Input::Text("shaking"), Input::Text(name), Input::Bool(pending)] => {
            let s = page.snapshot().ok()?;
            let e = s.layout.element(unique(&s, name, None, reason)? as usize)?;
            w.byte(s.layout.is_shaking(e, pending.then_some(name)).into())?;
        }
        [Input::Text("swappingChildren"), Input::Text(name)] => {
            let s = page.snapshot().ok()?;
            let instance = unique(&s, name, None, reason)?;
            let id = s.session.instances().get(instance as usize)?.identity;
            let swaps = s.display.drawing()?.swaps();
            w.byte(swaps.iter().any(|swap| swap.id == id.0 && swap.motion.is_some()).into())?;
        }
        [Input::Text("transitionState"), Input::Int(owner), Input::Int(child)] => {
            let s = page.snapshot().ok()?;
            if !s.allows_picture(None, true) { return None; }
            let exits = &s.display.drawing()?.exits;
            let lifted = exits.sources.iter().find(|source| source.id == owner as u64).is_some_and(|source| {
                source.lifted.iter().any(|lift| exits.sources[lift.index].id == child as u64)
            });
            w.byte(lifted.into())?;
        }
        [Input::Text("transitionState"), Input::Int(owner), Input::Text(name)] => {
            let s = page.snapshot().ok()?;
            if !s.allows_picture(None, true) { return None; }
            let id = owner as u64;
            let held = live.art.held.get(&id)?;
            if !held.2 { return None; }
            let exits = &s.display.drawing()?.exits;
            let sample = exits.samples.iter().find(|sample| sample.id == id)?;
            let (picture, child) = held.1.iter().find(|(picture, _)| picture.name.as_ref() == name)?;
            if child.is_some_and(|part| exits.skipped.contains(&(id, part))) { return None; }
            let opacity = sample.since(held.0).0.opacity;
            w.floats(&[picture.opacity, opacity, picture.opacity * opacity])?;
        }
        [Input::Text("transitionState"), Input::Int(owner), base] => {
            let s = page.snapshot().ok()?;
            let at = instance(page, owner).map(|at| at as usize);
            if at.is_some_and(|at| !s.allows_picture(Some(at), true)) { return None; }
            let entered = at.and_then(|at| s.layout.element(at)).and_then(|e| s.layout.transition_pose(e));
            let leaving = || {
                if !live.art.held.get(&(owner as u64))?.2 { return None; }
                s.display.drawing()?.exits.samples.iter().find(|sample| sample.id == owner as u64).map(|sample| sample.pose)
            };
            let pose = entered.or_else(leaving)?;
            let limit = loom_runtime::display::MotionLimits::of(s.session.trust()).blur;
            w.floats(&[pose.opacity, pose.blur(number(base)?, limit)])?;
            if entered.is_none() && s.allows_picture(None, true) {
                let held = live.art.held.get(&(owner as u64))?;
                let sample = s.display.drawing()?.exits.samples.iter().find(|sample| sample.id == owner as u64)?;
                if let [(picture, _)] = held.1.as_slice() {
                    let (pose, by) = sample.since(held.0);
                    let [width, height] = picture.size;
                    let rect = picture.place.then(by).bounds(Frame { x: 0., y: 0., width, height });
                    w.floats(&[pose.opacity * picture.opacity, rect.x, rect.y, rect.width, rect.height])?;
                }
            }
        }
        [Input::Text("transitionState")] => {
            let s = page.snapshot().ok()?;
            if !s.allows_picture(None, true) { return None; }
            let exits = &s.display.drawing()?.exits;
            w.byte((s.layout.has_entrances() || exits.is_leaving()).into())?;
            w.u32(exits.samples.len().try_into().ok()?)?;
        }
        [Input::Text("transitioning")] => {
            let s = page.snapshot().ok()?;
            w.byte((s.layout.has_entrances() || s.display.drawing()?.exits.is_leaving()).into())?;
        }
        [Input::Text("tabItem"), Input::Text(name)] => {
            let s = page.snapshot().ok()?;
            let e = s.layout.element(unique(&s, name, None, reason)? as usize)?;
            w.floats(&s.layout.tab_item(e)?)?;
        }
        [Input::Text("tabSpring")] => {
            if let Some(curve) = page.snapshot().ok()?.layout.tab_stretch_curve() {
                let loom_motion::CurveKind::Spring { mass, stiffness, damping, spring_duration } = curve.kind else { return None };
                w.floats(&[mass, stiffness, damping, spring_duration, curve.duration, curve.delay])?;
            }
        }
        [Input::Text("tabInteraction")] => {
            let (stretch, glow, picked) = page.snapshot().ok()?.layout.tab_interaction()?;
            w.byte(glow.map_or(0, |pressed| 1 + u8::from(pressed)) | u8::from(picked) << 2)?;
            if let Some(target) = stretch { w.floats(&target)?; }
        }
        [Input::Text("tabGlow")] => {
            if let Some((pressed, point)) = page.snapshot().ok()?.layout.tab_glow() {
                w.byte(pressed.into())?;
                w.floats(&point)?;
            }
        }
        [Input::Text("tabStretch")] => w.floats(&page.snapshot().ok()?.layout.tab_stretch()?)?,
        [Input::Text("tabLens"), time] => {
            if let Some((pose, moves)) = page.snapshot().ok()?.layout.tab_lens(number(time)?) {
                w.floats(&pose)?;
                w.byte(moves.into())?;
            }
        }
        [Input::Text(query @ ("tabState" | "tabMarker"))] => {
            let layout = page.snapshot().ok()?.layout;
            w.byte(u8::from(layout.tab_pressed()) | u8::from(layout.holds_tab()) << 1)?;
            if query == "tabMarker" {
                if let Some(marker) = layout.tab_marker() { w.floats(&marker)?; }
            }
        }
        [Input::Text("pointerTarget"), Input::Text(name)] => {
            let at = page.named_instance(name)?;
            let snapshot = page.snapshot().ok()?;
            if loom_runtime::controls::field_capture::protected_ancestor(snapshot.session, at as usize) { return None; }
            w.floats(&snapshot.layout.pointer_target(snapshot.layout.element(at as usize)?)?)?;
        }
        [Input::Text("presentation"), target, Input::Int(total)] => {
            let at = match target {
                Input::Text(name) => page.named_instance(name)?,
                Input::Int(id) => page.snapshot().ok()?.layout.mounted_instance(loom_runtime::identity::InstanceId(id as u64))?,
                _ => return None,
            };
            let id = page.session().instances().get(at as usize)?.identity;
            let shift = page.pin_scroll().and_then(|plan| {
                plan.local.get(&id).map(|y| if plan.fixed(id) { *y } else { y - plan.offset })
            });
            let motion = live.pins.as_ref().map_or(0., |p| p.residual(id));
            let snapshot = page.snapshot().ok()?;
            if loom_runtime::controls::field_capture::protected_ancestor(snapshot.session, at as usize) { return None; }
            let layout = snapshot.layout;
            let (shown, covers, moves, side, path, mask) = layout.presentation(layout.element(at as usize)?);
            let f = shown.frame;
            w.floats(&[f.x, f.y + shift.unwrap_or(0.) - motion, f.width, f.height, shown.opacity])?;
            w.floats(&[shown.turn.offset[0], shown.turn.offset[1] + motion])?;
            w.floats(&shown.fill.color.unwrap_or([0.; 4]))?;
            w.byte(covers.into())?;
            w.byte(moves.into())?;
            w.floats(&[shown.turn.scale[0], shown.border])?;
            w.floats(&shown.radii)?;
            w.byte(shown.smooth_corners.into())?;
            for field in [side, shown.trim.map(|t| t[1]), shown.window.map(|r| r.frame.width), shown.blur,
                          shown.shadow.map(|s| s.radius), shown.shadow.map(|s| s.opacity), shown.shadow.map(|s| s.offset[0]),
                          shown.reveal.map(|r| r.progress), shown.reveal.map(|r| r.count(usize::try_from(total).unwrap_or(0)) as f64), mask.map(|(_, end)| end)] {
                w.byte(field.is_some().into())?;
                if let Some(value) = field { w.floats(&[value])?; }
            }
            for data in [path, mask.map(|(path, _)| path)] {
                if let Some(data) = data {
                    let path = loom_vectors::path::Path::parse(data.as_bytes())?;
                    w.count(path.points.len() * 2)?;
                    for point in path.points { w.floats(&point)?; }
                } else {
                    w.count(0)?;
                }
            }
        }
        [Input::Text(kind @ ("shakeOffset" | "counterRolling")), Input::Text(name)] => {
            let at = page.named_instance(name)? as usize;
            let s = page.snapshot().ok()?;
            if loom_runtime::controls::field_capture::protected_ancestor(s.session, at) { return None; }
            let element = s.layout.element(at)?;
            match kind {
                "shakeOffset" => w.floats(&[s.layout.shake_offset(element)?])?,
                _ => w.byte(s.layout.counter_rolling(element).into())?,
            }
        }
        [Input::Text("nextWake")] | [Input::Text("nextWake" | "frameWake"), Input::Double(_)] => {
            let snapshot = page.snapshot().ok()?;
            let now = request.get(1).copied().and_then(number);
            let flight = snapshot.effects.iter().any(|effect| effect.flies() && !effect.awaiting_picture()).then(|| {
                let elapsed = (now.unwrap_or(snapshot.frame_seconds) - snapshot.frame_seconds).max(0.);
                1. / 60. - elapsed
            });
            let Some(scene) = snapshot.display.drawing() else {
                w.floats(&[flight?.max(0.)])?;
                return Some(w.0);
            };
            let wake = match request[0] {
                Input::Text("frameWake") if live.surface.renders_frames => scene.wake,
                Input::Text("frameWake") => scene.frame_wake(),
                _ => scene.next_wake(),
            };
            let at = scene.frame_time().unwrap_or(live.surface.now);
            let frame = page.session().next_frame(live.surface.now).map(|due| due - at);
            let wake = wake.into_iter().chain(frame).reduce(f64::min);
            let elapsed = now.zip(scene.frame_time()).map_or(0., |(now, at)| (now - at).max(0.));
            let mut wait = wake.map_or(f64::INFINITY, |wake| wake - elapsed);
            if let Some(flight) = flight { wait = wait.min(flight); }
            if let Some(due) = page.own_deadline() { wait = wait.min(due - now.unwrap_or(live.surface.now)); }
            if let Some(pins) = &live.pins {
                let (moving, deadline) = pins.schedule();
                if moving {
                    wait = 0.;
                } else if matches!(request[0], Input::Text("nextWake")) {
                    wait = wait.min(deadline - now.unwrap_or(live.surface.now));
                }
            }
            if live.screen_stack.as_ref().is_some_and(|nav| nav.turning()) { wait = wait.min(1. / 60.); }
            if wait.is_finite() { w.floats(&[wait.max(0.)])?; }
        }
        [Input::Text("chartLegend"), index, time] => {
            let s = page.snapshot().ok()?;
            let (i, _) = s.session.instances().iter().enumerate().filter(|(_, item)| item.kind == Kind::ChartLegend as u8).nth(integer(index)?)?;
            let e = s.layout.element(i)?;
            let frames = s.layout.chart_chips(e);
            let shift = s.layout.chart_shake(e, number(time)?);
            w.byte(shift.is_some().into())?;
            w.count(frames.len())?;
            if !frames.is_empty() {
                let command = s.display.drawing()?.commands.iter().find(|c| c.element == e && matches!(c.step, loom_runtime::display::Step::Control { .. }))?;
                let chart = command.chart(s.session, s.layout).ok()??;
                let legend = chart.chart_legend(live.surface.dark).ok()??;
                for (index, f) in frames.iter().enumerate() {
                    let offset = shift.filter(|&(n, _)| n == index).map_or(0., |(_, by)| by);
                    w.floats(&[f.x, f.y, f.width, f.height, offset])?;
                    w.byte(legend.chips.get(index)?.active.into())?;
                }
            }
        }
        [Input::Text("chartTransition"), index] => {
            let s = page.snapshot().ok()?;
            let instance = s.session.instances().iter().enumerate().filter(|(_, i)| i.kind == Kind::Chart as u8).nth(integer(index)?)?.0;
            let element = s.layout.element(instance)?;
            let (loading, reduced, reveal) = s.layout.chart_placeholder(element);
            w.byte(reduced.into())?;
            if loading {
                w.byte(0)?;
                w.string("loading")?;
                w.count(0)?;
                w.byte(0)?;
            } else {
                let command = s.display.drawing()?.commands.iter().find(|c| c.instance as usize == instance && matches!(c.step, loom_runtime::display::Step::Control { kind: Kind::Chart, .. }))?;
                let loom_runtime::display::Step::Control { frame, .. } = command.step else { return None };
                let source = command.chart(s.session, s.layout).ok()??;
                let describe = |w: &mut Writer, source: &loom_runtime::display::ChartSource<'_>| {
                    let shown = if source.shows_pie() { loom_charts::ChartKind::Pie } else { source.kind };
                    w.string(&format!("{shown:?}"))?;
                    let chart = source.stroke_chart(frame, live.surface.grid.backing, live.surface.dark).ok()??;
                    w.count(chart.sectors.len() * 6)?;
                    for sector in &chart.sectors {
                        let s = sector.slice;
                        w.floats(&[s.series as f64, s.sum, s.fraction, s.start_angle, s.end_angle, s.percent as f64])?;
                    }
                    Some(())
                };
                w.byte(source.zoomed_to_pie().into())?;
                describe(&mut w, &source)?;
                if let Some(progress) = reveal {
                    w.byte(1)?;
                    w.string("loading")?;
                    w.count(0)?;
                    w.floats(&[progress])?;
                } else if let Some((old, progress)) = source.previous(s.layout, element) {
                    w.byte(1)?;
                    describe(&mut w, &old)?;
                    w.floats(&[progress])?;
                } else {
                    w.byte(0)?;
                }
            }
        }
        [Input::Text("chart"), index] => {
            let s = page.snapshot().ok()?;
            let c = s.display.drawing()?.commands.iter().filter(|c| matches!(c.step, loom_runtime::display::Step::Control { kind: Kind::Chart, .. })).nth(integer(index)?)?;
            let loom_runtime::display::Step::Control { frame, .. } = c.step else { return None };
            let source = c.chart(s.session, s.layout).ok()??;
            let motion = source.motion?;
            let chart = source.stroke_chart(frame, live.surface.grid.backing, live.surface.dark).ok()??;
            let target = source.target_range().ok()?;
            let (left, right) = source.axes()?;
            let area = chart.local_plot;
            w.byte(s.layout.chart_moves(c.element).into())?;
            w.byte(source.shows_pie().into())?;
            w.floats(&[area.x, area.y, area.width, area.height, target.lower, target.upper,
                motion.range.lower, motion.range.upper, left.lower, left.upper])?;
            w.byte(right.is_some().into())?;
            if let Some(right) = right { w.floats(&[right.lower, right.upper])?; }
            for items in [&motion.weights, &motion.pops] {
                w.count(items.len())?;
                w.floats(items)?;
            }
            for right in [false, true] {
                let ticks = chart.vertical.iter().filter(|tick| tick.2 == right);
                w.count(ticks.clone().count())?;
                for tick in ticks { w.string(&tick.1)?; }
            }
            w.count(chart.strokes.len())?;
            for (_, points) in chart.strokes {
                w.count(points.len() * 2)?;
                for p in points { w.floats(&[p.x, p.y])?; }
            }
            w.count(chart.sectors.len())?;
            for sector in chart.sectors { w.floats(&[sector.angle])?; }
            if let Some(f) = motion.tooltip.get() { w.floats(&[f.x, f.y, f.width, f.height])?; }
        }
        [Input::Text("pie"), index] => {
            let snapshot = page.snapshot().ok()?;
            let scene = snapshot.display.drawing()?;
            let command = scene.commands.iter().filter(|c| matches!(c.step, loom_runtime::display::Step::Control { kind: Kind::PieChart, .. })).nth(integer(index)?)?;
            let mut sectors = Vec::new();
            let pie = command.pie_layers(snapshot.layout, scene, |ring| sectors.push(ring.sector))?;
            w.count(sectors.len())?;
            for s in sectors { w.floats(&[s.count as f64, s.radius, s.middle()])?; }
            w.floats(&[pie.total, pie.drifted])?;
            w.byte(pie.rolls.into())?;
            w.byte(pie.leaving.into())?;
            w.string(pie.hovered.unwrap_or_default())?;
            if let Some((text, opacity)) = pie.badge {
                w.string(text)?;
                w.floats(&[opacity])?;
            }
        }
        [Input::Text("sceneMotion")] => w.byte(page.snapshot().ok()?.session.scene_moving().into())?,
        [Input::Text("listChildren"), Input::Bool(enabled)] => page.list_children(enabled, true),
        [Input::Text("listChildren"), Input::Bool(enabled), Input::Bool(reuse)] => page.list_children(enabled, reuse),
        [Input::Text("rowReplay")] => {
            let scene = page.snapshot().ok()?.display.drawing()?;
            w.count(scene.replayed_rows)?;
            w.count(scene.resting_rows)?;
        }
        [Input::Text("listedChildren")] => w.count(page.snapshot().ok()?.display.drawing()?.listed)?,
        [Input::Text("needsHostTexts")] => w.byte((!page.needed_host_texts().is_empty()).into())?,
        [Input::Text("neededHostTexts"), ref args @ ..] => {
            match args {
                [] => {}
                [Input::List(items)] => {
                    let names = items.iter().copied().map(super::text).collect::<Option<Vec<_>>>()?;
                    live.register_host_texts(&names);
                }
                _ => return None,
            }
            let needed = live.page.needed_host_texts();
            let count = needed.len().min(loom_runtime::layout::host_text::MAX_BATCH);
            w.count(count)?;
            for (name, generation) in &needed[..count] {
                w.string(name)?;
                w.put(&generation.to_le_bytes())?;
            }
        }
        [Input::Text("hostTextLayouts"), Input::List(items)] => {
            let decoded = decode_host_text_batch(items)?;
            let affected = page.put_host_text_layouts(decoded);
            if !affected.is_empty() {
                live.metrics.forget_hosted_texts(page.session(), &affected);
            }
            w.byte(1)?;
        }
        [Input::Text("dropHostTexts"), Input::List(items)] => {
            let names = items.iter().copied().map(super::text).collect::<Option<Vec<_>>>()?;
            let affected = page.drop_host_texts(&names);
            if !affected.is_empty() {
                live.metrics.forget_hosted_texts(page.session(), &affected);
            }
            w.byte(1)?;
        }
        [Input::Text("wallpaperCounts")] => {
            let (drawn, retained) = page.snapshot().ok()?.display.drawing()?.wallpaper_counts();
            w.count(drawn)?;
            w.count(retained)?;
        }
        [Input::Text("fliesPast"), instance] => {
            let instance = match instance {
                Input::Null => None,
                at => Some(integer::<u32>(at)?),
            };
            w.byte(page.flies_past(instance, live.surface.now).into())?;
        }
        [Input::Text("needsWallpaper")] => w.byte(page.snapshot().ok()?.layout.needs_theme_wallpaper().into())?,
        [Input::Text("listHeight"), name, Input::Bool(outside)] => {
            let snapshot = page.snapshot().ok()?;
            let height = super::text(name).and_then(|id| page.scroll_instance(Some(id))).or_else(|| page.scroll_instance(None))
                .and_then(|index| snapshot.layout.element(index as usize))
                .and_then(|element| {
                    let tree = &snapshot.layout.layout.tree;
                    let scroll = tree.scroll(element)?;
                    let extra = if outside { (snapshot.viewport.height - tree.n(element).frame.height).max(0.) } else { 0. };
                    Some(extra + scroll.content.height - scroll.inset_top - scroll.inset_bottom)
                });
            w.floats(&[height.unwrap_or_default()])?;
        }
        [Input::Text("leaving")] => w.byte(page.snapshot().ok()?.display.drawing().is_some_and(|scene| scene.exits.is_leaving()).into())?,
        [Input::Text("wallpaperPhase"), Input::Text(id)] => {
            let at = page.named_instance(id)?;
            let layout = page.snapshot().ok()?.layout;
            w.u64(layout.wallpaper_phase(layout.element(at as usize)?)? as u64)?;
        }
        [Input::Text("loadMore")] => {
            for id in page.host_load_more().ok()? {
                w.string(&id)?;
            }
        }
        [Input::Text("native"), Input::List(kinds), ..] => {
            let wanted = super::media_slots::requested(kinds)?;
            live.media_in_slots = wanted[usize::from(Kind::Media as u8)];
            let snapshot = page.snapshot().ok()?;
            let protected = match &request[2..] {
                [] => &[][..],
                [Input::List(nodes)] => *nodes,
                _ => return None,
            };
            let instances = snapshot.session.instances();
            let field = !protected.is_empty() && instances.iter().any(|i| {
                i.kind == loom_runtime::layout::tree::Kind::TextField as u8 &&
                    protected.iter().any(|n| matches!(n, Input::Int(node) if *node == i64::from(i.node.0)))
            });
            let mut state = 0;
            for (at, _) in instances.iter().enumerate().filter(|(_, i)| wanted[usize::from(i.kind)]) {
                if super::media_slots::skip(&snapshot, at) { continue }
                if !super::media_slots::is_slot(&snapshot, at) { state = 1; break }
                state = 3;
            }
            w.byte(if field { 2 } else { state })?;
        }
        [Input::Text("mediaSlots")] => super::media_slots::write(page, live.surface.now, &[Input::Int(loom_runtime::layout::tree::Kind::Media as i64)], &mut w)?,
        [Input::Text(mode @ ("mediaSlots" | "mediaUpdates" | "movingMedia")), Input::List(kinds), Input::Int(since), Input::Bool(controls), ref rest @ ..] => {
            let (presented, shields, still, drawn_faces) = match rest {
                [] => (&[][..], false, &[][..], false),
                [Input::List(presented)] => (*presented, false, &[][..], false),
                [Input::List(presented), Input::Bool(shields)] => (*presented, *shields, &[][..], false),
                [Input::List(presented), Input::Bool(shields), Input::List(still)] => (*presented, *shields, *still, false),
                // Native controls consume a sampled placement, not detached playback tracks.
                [Input::List(presented), Input::Bool(shields), Input::List(still), Input::Bool(drawn)] if controls && mode != "movingMedia" =>
                    (*presented, *shields, *still, *drawn),
                _ => return None,
            };
            let (changes, hosted_views) = if mode == "movingMedia" { (&mut live.moving_media, None) } else { (&mut live.media, Some((&mut live.hosted_views, id))) };
            if live.display_link && mode == "mediaSlots" && !controls {
                changes.playback.begin(live.surface.now, &page.snapshot().ok()?, false);
            }
            changes.write(page, live.surface.now, kinds, since as u64, controls, presented, shields, still, drawn_faces, mode, hosted_views, &mut w)?
        }
        [Input::Text("hostedExit"), Input::Int(key), Input::Bool(entered)] => {
            let tracks = live.hosted_views.leave(key as u64, entered, live.surface.now, &page.snapshot().ok()?);
            w.count(tracks.len())?;
            for track in tracks { track.write(&mut w)?; }
        }
        [Input::Text("mediaSlots"), Input::List(kinds)] => super::media_slots::write(page, live.surface.now, kinds, &mut w)?,
        [Input::Text("visiblePlayback"), Input::List(players), x, y, width, height, slid, distance] => {
            let viewport = loom_motion::Rect::new(number(x)?, number(y)?, number(width)?, number(height)?);
            super::media_slots::visible_playback(page, players, viewport, slide(slid, distance)?, &mut w)?;
        }
        [Input::Text("mediaInside"), target] => {
            let at = match target {
                Input::Text(name) => page.named_instance(name)?,
                Input::Int(identity) => page.snapshot().ok()?.layout.mounted_instance(loom_runtime::identity::InstanceId(identity as u64))?,
                Input::List([Input::Int(node), Input::Int(ordinal)]) => resolve(page, *node, *ordinal)?,
                _ => return None,
            };
            let snapshot = page.snapshot().ok()?;
            let layout = snapshot.layout;
            let root = layout.element(at as usize)?;
            let slots = snapshot.session.instances().iter().enumerate().filter(|(i, item)| {
                (item.kind == Kind::Media as u8 || super::media_slots::is_hosted_field(&snapshot, *i))
                    && layout.element(*i).is_some_and(|e| e == root || layout.is_inside(e, root))
            });
            for (_, item) in slots { w.u64(item.identity.0)?; }
        }
        [Input::Text("platformNodes"), Input::Bool(pins)] => {
            let session = page.snapshot().ok()?.session;
            let all = session.instances();
            let mut keep = vec![false; all.len()];
            let mut lists = false;
            let drops = session.document().tree.properties.iter().any(|p| matches!(p.key, 184 | 185));
            for (at, item) in all.iter().enumerate() {
                if item.kind == 30 && item.properties.slice(session.properties())?.iter().any(|p| p.key == 192 && session.values().truth(p.value).unwrap_or(true)) { return None }
                let lazy = item.kind == 16 && session.lazy_rows(item.identity).is_some();
                if !lazy && !matches!(item.kind, 12 | 30) { continue }
                lists |= lazy;
                let mut parent = Some(at);
                while let Some(index) = parent {
                    if keep[index] { break }
                    let ancestor = all.get(index)?;
                    if ancestor.row_index.is_some() { return None }
                    keep[index] = true;
                    parent = ancestor.parent.map(|p| p as usize);
                }
            }
            if !lists && !pins { return None }
            *keep.first_mut()? = true;
            w.byte(drops.into())?;
            w.count(keep.iter().filter(|&&kept| kept).count())?;
            let mut nodes = std::collections::HashSet::new();
            for (at, item) in all.iter().enumerate().filter(|(at, _)| keep[*at]) {
                if !nodes.insert(item.node) { return None }
                w.u64(item.identity.0)?;
                w.u32(item.node.0)?;
                w.byte(item.kind)?;
                // What an action of a list is given besides the two places of a moved row.
                if item.kind == 16 { write_locals(session, at as u32, &mut w, None, std::iter::empty())?; }
                w.u32(item.parent.map_or(u32::MAX, |parent| all[parent as usize].node.0))?;
                let mut props = item.properties.slice(session.properties())?.iter().filter(|p| {
                    matches!(item.kind, 12 | 30 | 13 | 33) && p.action.is_none() && p.binding.is_none()
                });
                w.count(props.clone().count())?;
                for p in &mut props {
                    w.put(&p.key.to_le_bytes())?;
                    w.value(session.values(), p.value, 0)?;
                }
            }
        }
        [Input::Text("tabBoundary"), Input::Bool(back)] => {
            let current = page.focused_identity();
            let edge = page.tab_stop(None, back).ok()?;
            let items = page.snapshot().ok()?.session.instances();
            let boundary = edge.and_then(|at| items.get(at as usize)).is_some_and(|item| Some(item.identity) == current);
            w.byte(boundary.into())?;
        }
        [Input::Text("focusRoute"), from, Input::Text(key)] if key.len() <= 128 => {
            let id = match from {
                Input::Null => page.focused_identity().map(|id| id.0 as i64),
                Input::Int(id) => Some(id),
                _ => return None,
            };
            let takes = if let Some(id) = id {
                instance(page, id).and_then(|at| page.focus_takes_key(at, key)).or_else(|| { *reason = Reason::Stale; None })?
            } else { false };
            w.byte(takes.into())?;
        }
        [Input::Text("keyboardStep"), Input::Bool(fields), Input::Bool(forward), from] => {
            let current = identity(page, from).and_then(|id| instance(page, id));
            let (stop, multiple) = if fields {
                page.editor_stop(current, forward).ok()?
            } else {
                (page.tab_stop(current, forward).ok()?, false)
            };
            w.byte(multiple.into())?;
            if let Some(at) = stop {
                w.u64(page.snapshot().ok()?.session.instances().get(at as usize)?.identity.0)?;
            }
        }
        [Input::Text("tabStop"), direction, from] => {
            let current = focus_target(page, from).or_else(|| { *reason = Reason::Stale; None })?;
            let stop = match direction {
                Input::Bool(forward) => page.tab_stop(current, forward),
                Input::Text("editor") => {
                    let after = current.or_else(|| page.focused_identity().and_then(|id| instance(page, id.0 as i64)));
                    page.first_editor(after)
                }
                _ => return None,
            };
            if let Some(next) = stop.ok()? {
                let items = page.snapshot().ok()?.session.instances();
                let item = items.get(next as usize)?;
                w.u64(u64::from(item.node.0) << 32 | u64::from(crate::mac_display::name(items, next as usize)))?;
                w.u32(next)?;
                w.u64(item.identity.0)?;
                for (scroll, delta) in page.tab_reveal(next).ok()? {
                    w.u32(scroll)?;
                    w.floats(&[delta])?;
                }
            } else {
                w.u64(u64::MAX)?;
            }
        }
        [Input::Text("revealSteps"), Input::Int(index), Input::Int(identity)] => {
            let at = u32::try_from(index).ok()?;
            if page.snapshot().ok()?.session.instances().get(at as usize)?.identity.0 != identity as u64 {
                return None;
            }
            for (scroll, distance) in page.reveal_steps(at).ok()? {
                w.u32(page.snapshot().ok()?.session.instances().get(scroll as usize)?.node.0)?;
                w.floats(&[distance])?;
            }
        }
        [Input::Text("tabRing"), ref target @ ..] => {
            let (identity, args) = match target {
                [] => (page.focused_identity()?.0 as i64, target),
                [Input::Int(id), args @ ..] => (*id, args),
                _ => return None,
            };
            let slide = match args {
                [] => None,
                &[scroll, distance] => super::interaction::slide(scroll, distance)?,
                _ => return None,
            };
            let at = if target.is_empty() {
                instance(page, identity).filter(|&at| page.tab_visible(at))
            } else {
                page.host_tab_ring(loom_runtime::identity::InstanceId(identity as u64))
            };
            if let Some(at) = at {
                w.u32(at)?;
                if let Some(ring) = page.tab_ring(at, slide) {
                    w.floats(&[ring.frame.x, ring.frame.y, ring.frame.width, ring.frame.height, ring.radius])?;
                }
            } else {
                w.u32(u32::MAX)?;
            }
        }
        [Input::Text("firstEditor"), ref selector @ ..] => {
            let target = match selector {
                [] => page.first_editor(None),
                [Input::Text(name)] => page.find_target(loom_runtime::controls::typing::InputTarget::Within(name)),
                _ => return None,
            };
            if let Some(at) = target.ok()? {
                w.u64(page.snapshot().ok()?.session.instances().get(at as usize)?.identity.0)?;
            }
        }
        [Input::Text("entryCommand"), Input::Text(key), flags] => {
            use loom_runtime::controls::key_entry::{Action, desktop_key};
            if let Action::Command(action, shift) = desktop_key(key, integer(flags)?) {
                w.string(action)?;
                w.byte(shift.into())?;
            }
        }
        [Input::Text("fieldOrder"), Input::Text(name), Input::Bool(secret_only)] => {
            if let Some(at) = page.named_field(name, secret_only).ok()? {
                w.u64(page.snapshot().ok()?.session.instances().get(at as usize)?.identity.0)?;
            }
        }
        [Input::Text("fieldOrder")] => {
            for item in page.snapshot().ok()?.session.instances() {
                if hosted_editor(item.kind) {
                    w.put(&item.identity.0.to_le_bytes())?;
                }
            }
        }
        [Input::Text("field"), Input::Int(instance)] => {
            let at = u32::try_from(instance).ok()?;
            let session = page.snapshot().ok()?.session;
            let item = session.instances().get(at as usize)?;
            if !hosted_editor(item.kind) && !matches!(Kind::from_code(item.kind), Some(Kind::Scroll | Kind::HScroll)) {
                return None;
            }
            let locals = session.instance_locals(at)?;
            w.u32(item.node.0)?;
            w.count(locals.len())?;
            for &value in locals {
                w.value(session.values(), value, 0)?;
            }
        }
        [Input::Text("isBusy"), Input::Int(field)] => {
            let at = instance(page, field)?;
            w.put(&[loom_runtime::access::waits(page.snapshot().ok()?.session, at).ok()?.into()])?;
        }
        [Input::Text("wheelAxis")] => {
            use loom_runtime::controls::wheel::Axis;
            w.string(match page.wheel_axis()? {
                Axis::Vertical => "vertical",
                Axis::Horizontal => "horizontal",
            })?;
        }
        [Input::Text("rowIcon"), Input::Text(name)] => {
            use loom_runtime::display::{Effect, Step};
            let snapshot = page.snapshot().ok()?;
            let scene = snapshot.display.drawing()?;
            for (index, command) in scene.commands.iter().enumerate().rev() {
                let Step::RowLabel { label, frame } = command.step else { continue };
                let icon = scene.row_labels.get(label as usize)?;
                if icon.size.is_some() || icon.text.as_ref() != name { continue }
                if loom_runtime::controls::field_capture::protected_ancestor(snapshot.session, command.instance as usize) { return None; }
                let mut place = Affine::moved(0., 0.);
                for group in scene.commands[..index].iter().rev() {
                    if let Step::Group { effect: Effect::Transform(turn), end } = group.step && end as usize > index {
                        place = place.then(turn);
                    }
                }
                let shown = place.bounds(frame);
                w.floats(&[shown.x, shown.y, shown.width, shown.height])?;
                break;
            }
        }
        [Input::Text("swipes")] => {
            live.told_swipes = super::swipes::swipes(page);
            super::swipes::write(&mut w, page.session(), &live.told_swipes)?;
        }
        [Input::Text("swipes"), Input::Int(row)] => {
            let (offset, is_held) = page.swiped_place(loom_runtime::identity::InstanceId(row as u64))?;
            w.floats(&[offset])?;
            w.byte(is_held.into())?;
        }
        [Input::Text("elementPoint"), way, x, y] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            if let Some(point) = page.element_point(id, loom_runtime::controls::Point { x: number(x)?, y: number(y)? }).ok()? {
                w.floats(&[point.x, point.y])?;
            }
        }
        [Input::Text("elementPlace"), way] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            if let Some(place) = page.element_place(id).ok()? {
                w.floats(&[place.a, place.b, place.c, place.d, place.tx, place.ty])?;
            }
        }
        [Input::Text("rowWheel"), ref event @ .., scroll, distance] => {
            let slide = super::interaction::slide(scroll, distance)?;
            w.byte(super::swipes::wheel(page, event, slide)?)?;
        }
        [Input::Text("onOpenRow"), x, y, scroll, distance] => {
            let slide = super::interaction::slide(scroll, distance)?.map(|(instance, distance)| loom_runtime::page::Scroll { instance, distance });
            let point = loom_runtime::controls::Point { x: number(x)?, y: number(y)? };
            w.byte(page.lies_on_open_row(point, slide).ok()?.into())?;
        }
        [Input::Text("rowSettles")] => {
            let rows = page.settling_rows();
            let snapshot = page.snapshot().ok()?;
            super::swipes::write_settles(&mut w, snapshot, rows)?;
        }
        [Input::Text("openRow")] | [Input::Text("openRow"), Input::Bool(_)] => {
            if let Some((row, name)) = page.open_row() {
                w.byte(1 | u8::from(row.is_active) << 1 | u8::from(row.is_open) << 2 | u8::from(row.is_tracked) << 3 | u8::from(row.clicks) << 4 | u8::from(row.has_edge) << 5)?;
                w.string(&name)?;
                if matches!(request.get(1), Some(Input::Bool(true))) {
                    for button in page.buttons_without_icons() {
                        w.string(&button.id)?;
                        w.floats(&button.color)?;
                        w.floats(&[button.icon_side])?;
                    }
                }
            } else {
                w.byte(0)?;
            }
        }
        [Input::Text("cleared")] => super::swipes::write_keys(&mut w, page.take_cleared_tokens().into_iter().map(super::swipes::without_argument).collect())?,
        [Input::Text("effectCount")] => {
            let snapshot = page.snapshot().ok()?;
            w.count(snapshot.effects.iter().filter(|effect| !loom_runtime::page::effects::draws(&effect.name)).count())?;
        }
        [Input::Text("barKnobs"), ref geometry @ ..] => {
            let mut values = [0.0; 9];
            if geometry.len() != values.len() {
                return None;
            }
            for (value, &input) in values.iter_mut().zip(geometry) {
                *value = number(input)?;
            }
            let [width, height, content, offset, scale, top, bottom, chrome_top, chrome_bottom] = values;
            let knobs = loom_runtime::controls::scroll::Indicator::knobs(page.indicator_style(), [width, height], content, offset, scale, [top, bottom], [chrome_top, chrome_bottom]);
            for (frame, radius) in knobs.into_iter().flatten() {
                w.floats(&frame)?;
                w.floats(&[radius])?;
            }
        }
        [Input::Text("pressedBar")] => {
            if let Some(at) = page.pressed_scroll_bar() {
                let item = page.session().instances().get(at as usize)?;
                w.u64(item.identity.0)?;
                w.u32(item.node.0)?;
                w.byte(page.holds_scroll_thumb().into())?;
            }
        }
        [Input::Text("activation")] => {
            if let Some((id, node)) = live.activation.take() {
                w.put(&id.to_le_bytes())?;
                w.u32(node)?;
            }
        }
        [Input::Text("keys")] => super::swipes::write_keys(&mut w, std::mem::take(&mut live.key_calls))?,
        [Input::Text("rowChanges"), Input::Int(node), Input::Int(count), previous] => {
            let session = page.snapshot().ok()?.session;
            let node = u32::try_from(node).ok()?;
            let mut lists = session.instances().iter().filter(|item| item.node.0 == node && session.lazy_rows(item.identity).is_some());
            let id = lists.next()?.identity;
            let (total, next) = session.lazy_rows(id)?;
            if lists.next().is_some() || u32::try_from(count).ok()? != total {
                return None;
            }
            let retained = session.retained_rows(id)?;
            let previous = super::list(previous)?;
            let mut old = previous.iter().copied().map(integer::<u32>).collect::<Option<Vec<_>>>()?;
            old.sort_unstable();
            let leaving: Vec<_> = old.iter().copied().filter(|i| !next.contains(i) && retained.binary_search(i).is_err()).collect();
            let mut arriving: Vec<_> = next.chain(retained.iter().copied()).filter(|i| old.binary_search(i).is_err()).collect();
            if !retained.is_empty() {
                arriving.sort_unstable();
            }
            for rows in [leaving, arriving] {
                w.count(rows.len())?;
                for index in rows {
                    w.u32(index)?;
                }
            }
        }
        [Input::Text("rowHandles"), Input::List(ways)] => {
            let snapshot = page.snapshot().ok()?;
            for row in row_ways::rows(page, ways)? {
                let at = row.and_then(|id| snapshot.layout.mounted_instance(id));
                w.u64(row.map_or(0, |id| id.0))?;
                w.u32(at.unwrap_or(u32::MAX))?;
            }
        }
        [Input::Text("presentation"), owner, x, y] => {
            let identity = identity(page, owner)?;
            let at = instance(page, identity)?;
            lift(page)?;
            let hit = page.presentation_hit(at, Point { x: number(x)?, y: number(y)? }).ok()??;
            w.put(&identity.to_le_bytes())?;
            w.byte(hit.into())?;
        }
        [Input::Text("foreground"), x, y] => {
            lift(page)?;
            w.byte(page.foreground_hit(Point { x: number(x)?, y: number(y)? }).ok()?.into())?;
        }
        [Input::Text("hostedPlanes"), Input::Int(host), Input::List(media), Input::List(slots)] => {
            let (media, slots) = (super::interaction::missed_layers(media)?, super::interaction::missed_layers(slots)?);
            let found = super::raised::hosted(page, &mut live.raised, host as u64, &media, &slots)?;
            w.count(found.scrolls.len())?;
            for (scroll, views) in found.scrolls {
                w.u64(scroll.0)?;
                w.count(views.len())?;
                for view in views { w.u64(view.0)?; }
            }
            w.count(found.parts.len())?;
            for (view, part) in found.parts {
                w.u64(view.0)?;
                w.u64(part.0)?;
            }
            w.count(found.unraised.len())?;
            for view in found.unraised { w.u64(view.0)?; }
        }
        // A press over the host's native views. The answer is 0, 1, or 2 and a slot: the slot's host layer
        // has a shape of its own that the outcome depends on, so the host asks it and asks here again.
        [Input::Text("foreground"), x, y, scroll, part, Input::List(shaped), Input::List(missed)] => {
            let point = Point { x: number(x)?, y: number(y)? };
            lift(page)?;
            let snapshot = page.snapshot().ok()?;
            let at = |id: Input<'_>| match id {
                Input::Int(id) => snapshot.layout.mounted_instance(loom_runtime::identity::InstanceId(id as u64)),
                _ => None,
            };
            let (scroll, part) = (at(scroll), at(part));
            drop(snapshot);
            if let Some(scroll) = scroll {
                let f = page.inspected_frame(scroll).ok()?;
                if !(point.x >= f.x && point.y >= f.y && point.x < f.x + f.width && point.y < f.y + f.height) {
                    w.byte(0)?;
                    return Some(w.0);
                }
            }
            let raised = super::raised::views(page, &live.raised, scroll, part)?;
            let missed = super::interaction::missed_layers(missed)?;
            let shaped = super::interaction::missed_layers(shaped)?;
            let mut without = |layers: Vec<loom_runtime::identity::InstanceId>| {
                page.miss_layers(layers);
                let hit = page.foreground_hit_among(point, &raised);
                page.miss_layers(Vec::new());
                hit.ok()
            };
            if !without(missed.clone())? {
                w.byte(0)?;
            } else if shaped.is_empty() || without([&missed[..], &shaped[..]].concat())? {
                w.byte(1)?;
            } else {
                // The first shaped slot whose absence, with those before it, changes the answer.
                let mut absent = missed;
                let mut asked = None;
                for layer in shaped {
                    absent.push(layer);
                    if !without(absent.clone())? {
                        asked = Some(layer);
                        break;
                    }
                }
                w.byte(2)?;
                w.u64(asked?.0)?;
            }
        }
        [Input::Text("takesDrops")] => w.byte(page.takes_drops().ok()?.into())?,
        [Input::Text("hostsEmitters")] => page.set_hosts_emitters(None),
        [Input::Text("hostsEmitters"), seconds, lifetime, particles] => {
            page.set_hosts_emitters(Some(EmitterBudget { seconds: number(seconds)?, lifetime: number(lifetime)?, particles: number(particles)? }));
        }
        [Input::Text("dropShield"), x, y, width, height, ref window @ ..] => {
            let area = loom_runtime::model::Frame { x: number(x)?, y: number(y)?, width: number(width)?, height: number(height)? };
            let shield = match *window {
                [Input::Bool(in_scrolls)] => {
                    use loom_render::planes::{ABOVE, Planes, Raised};
                    let raised = if in_scrolls { Raised::InScrolls } else { Raised::OutsideScrolls };
                    let (mut planes, mut path) = (Planes::new(Vec::new(), raised), Vec::new());
                    page.drop_shield_where(area, |session, instance| planes.of(session, instance, &mut path) == ABOVE)
                }
                [Input::Int(host)] => {
                    let raised = super::raised::drawn(page, host as u64)?;
                    page.drop_shield_where(area, |_, instance| raised.contains(&instance))
                }
                _ => page.drop_shield(area),
            }.ok()?;
            if let Some(shield) = shield {
                w.byte(shield.kinds.bits())?;
                w.floats(&[shield.area.x, shield.area.y, shield.area.width, shield.area.height])?;
            }
        }
        [Input::Text("textureSource"), Input::Text(name), Input::Text(consumer)] => {
            let snapshot = page.snapshot().ok()?;
            let layout = snapshot.layout;
            let element = |id| layout.element(page.named_instance(id)? as usize);
            let reader = if consumer.is_empty() { u32::MAX } else { element(consumer)? };
            let source = loom_runtime::controls::field_capture::texture_source(&snapshot, reader, name)?;
            w.byte(u8::from(source != element(name)? || !layout.layout.tree.is_live(source)))?;
        }
        [Input::Text("headerAt"), Input::Int(id), offset] => {
            let at = instance(page, id)?;
            let snapshot = page.snapshot().ok()?;
            let rows = snapshot.layout.element(at as usize)?;
            let offset = number(offset).filter(|n| n.is_finite())?;
            let (index, dy) = snapshot.layout.header_at(rows, snapshot.viewport, offset).unwrap_or((u32::MAX, 0.));
            w.u32(index)?;
            w.floats(&[dy])?;
        }
        [Input::Text("gridEdit"), Input::Int(id), offset] => {
            page.capture_host_grid(loom_runtime::identity::InstanceId(id as u64), number(offset).filter(|n| n.is_finite())?);
        }
        [Input::Text("moveDisplayRow"), list, from, to, ref options @ ..] => {
            let held = match options {
                [] => false,
                [Input::Bool(held)] => *held,
                _ => return None,
            };
            let id = identity(page, list)?;
            let instance = instance(page, id)?;
            let id = loom_runtime::identity::InstanceId(id as u64);
            let (from, to) = (integer(from)?, integer(to)?);
            if !page.drags_rows_of(id) && !page.take_cancelled_row_move(id, from, to) {
                let sized = page.with_session(|s| {
                    let node = s.instances()[instance as usize].node;
                    let tree = &s.document().tree;
                    let sized = tree.node(node).and_then(|n| n.properties.slice(&tree.properties))
                        .is_some_and(|props| props.iter().any(|p| p.key == 290));
                    s.step(&[loom_runtime::session::Event::Reorder { instance, from, to }])?;
                    if !held { s.release_display_order(id); }
                    Ok(sized && s.lazy_rows(id).is_some())
                }).ok()?;
                if sized { page.host_row_facts(id).ok()?; }
            }
            w.byte(1)?;
        }
        [Input::Text("releaseDisplayOrder"), Input::Int(id)] => {
            let id = loom_runtime::identity::InstanceId(id as u64);
            if !page.drags_rows_of(id) {
                page.with_session(|s| { s.release_display_order(id); Ok(()) }).ok()?;
            }
            w.byte(1)?;
        }
        [Input::Text("rowOrder"), Input::Int(node), Input::Int(name)] => {
            let at = resolve(page, node, name)?;
            let session = page.snapshot().ok()?.session;
            let list = session.instances().get(at as usize).filter(|item| item.kind == Kind::ForEach as u8)?;
            w.u32(at)?;
            w.byte(session.display_order(list.identity).is_some().into())?;
            for (index, item) in session.instances().iter().enumerate() {
                if item.parent == Some(at) && let Some(key) = item.row_key {
                    w.value(session.values(), key, 0)?;
                    w.u64(item.identity.0)?;
                    w.value(session.values(), *session.instance_locals(index.try_into().ok()?)?.last()?, 0)?;
                }
            }
        }
        [Input::Text("rowHole")] => {
            if let Some(hole) = page.lifted_row_hole() {
                w.count(hole)?;
            }
        }
        [Input::Text("surface"), Input::Text(name)] => {
            let at = page.named_instance(name)?;
            let snapshot = page.snapshot().ok()?;
            let layout = snapshot.layout;
            let session = snapshot.session;
            let items = session.instances();
            let item = items.get(at as usize)?;
            if loom_runtime::controls::field_capture::texture_source(&snapshot, u32::MAX, name)? != layout.element(at as usize)? { return None; }
            let row = std::iter::successors(Some(item), |i| i.parent.and_then(|p| items.get(p as usize))).find(|i| {
                Kind::from_code(i.kind) == Some(Kind::Group) && i.parent.and_then(|p| items.get(p as usize)).is_some_and(|parent| {
                    Kind::from_code(parent.kind) == Some(Kind::ForEach) &&
                        parent.properties.slice(session.properties()).is_some_and(|props| props.iter().any(|p| p.key == 114 && p.action.is_some()))
                })
            }).map(|i| i.identity);
            w.put(&item.identity.0.to_le_bytes())?;
            let f = page.inspected_frame(at).ok()?;
            let clip = page.anchor(at, None).ok()??;
            w.floats(&[f.x, f.y, f.width, f.height, clip.x, clip.y, clip.width, clip.height])?;
            w.byte(row.is_some_and(|id| page.is_movable_row_for_identity(id).unwrap_or(false)).into())?;
        }
        [Input::Text("textRoll"), Input::Int(identity)] => {
            let s = page.snapshot().ok()?;
            let at = s.layout.mounted_instance(loom_runtime::identity::InstanceId(identity as u64))?;
            if loom_runtime::controls::field_capture::protected_ancestor(s.session, at as usize) { return None; }
            let roll = s.layout.text_roll(s.layout.element(at as usize)?);
            w.byte(roll.is_some().into())?;
            if let Some(roll) = roll.filter(|roll| roll.at.is_some()) { w.floats(&[roll.progress])?; }
        }
        [Input::Text("elementName"), Input::Int(identity)] => {
            let snapshot = page.snapshot().ok()?;
            let at = snapshot.layout.mounted_instance(loom_runtime::identity::InstanceId(identity as u64))?;
            let element = snapshot.layout.element(at as usize)?;
            w.string(&snapshot.layout.id(snapshot.session, element))?;
        }
        [Input::Text("namedParts"), Input::Text(name)] => {
            let snapshot = page.snapshot().ok()?;
            let layout = snapshot.layout;
            let tree = &layout.layout.tree;
            let mut pending = vec![layout.element(page.named_instance(name)? as usize)?];
            while let Some(element) = pending.pop() {
                if !tree.is_live(element) || tree.style(element).has(loom_runtime::layout::style::flag::HIDDEN) { continue; }
                let id = layout.id(snapshot.session, element);
                if !id.is_empty() { w.string(&id)?; }
                pending.extend_from_slice(tree.children(element));
            }
        }
        [Input::Text("keepPressedHost"), way] => {
            let id = match way {
                Input::Null => None,
                _ => row_ways::rows(page, &[way])?.pop()?,
            };
            page.keep_pressed_host(id);
            w.byte(1)?;
        }
        [Input::Text("keepSpokenRow"), Input::Text(name)] => {
            page.keep_spoken_row(name);
            w.byte(1)?;
        }
        [Input::Text("revealLists")] => {
            let session = page.snapshot().ok()?.session;
            for row in session.instances() {
                if session.lazy_rows(row.identity).is_some() {
                    w.u64(row.identity.0)?;
                    w.u64(session.row_facts_revision(row.identity).ok()?)?;
                }
            }
        }
        [Input::Text("bodyDisplacement"), Input::Text(id)] => {
            let at = page.named_instance(id)?;
            let snapshot = page.snapshot().ok()?;
            let item = snapshot.session.instances().get(at as usize)?;
            w.floats(
                &snapshot
                    .display
                    .drawing()?
                    .body_displacement(item.identity)?,
            )?;
        }
        [Input::Text("codeCells"), Input::Text(id), time] => {
            let at = page.named_instance(id)?;
            let snapshot = page.snapshot().ok()?;
            let cells = snapshot.display.drawing()?.shown_code_cells(snapshot.session, at, number(time)?)?;
            w.put(&cells)?;
        }
        [Input::Text("linearBar"), Input::Text(id)] => {
            let at = page.named_instance(id)? as usize;
            let snapshot = page.snapshot().ok()?;
            let scene = snapshot.display.drawing()?;
            let identity = snapshot.session.instances().get(at)?.identity;
            let (bar, ranges, wait) = scene.linear_bar(identity)?;
            w.floats(&[wait.unwrap_or(-1.)])?;
            w.byte(scene.scrubber_name(snapshot.layout.element(at)?).is_some().into())?;
            w.byte(bar.preview.is_some().into())?;
            w.count(ranges.len())?;
            for r in [bar.container, bar.progress, bar.fetching].into_iter().chain(bar.preview).chain(ranges.iter().copied()) {
                w.floats(&[r.min_x(), r.min_y(), r.width(), r.height()])?;
            }
        }
        [Input::Text("voicePlayback"), Input::Text(id)] => {
            let at = page.named_instance(id)?;
            let snapshot = page.snapshot().ok()?;
            let item = snapshot.session.instances().get(at as usize)?;
            let voice = snapshot.display.drawing()?.voice_playback(item.identity)?;
            w.count(voice.bands.len())?;
            for band in voice.bands {
                w.floats(&band.scale)?;
                w.floats(&[f64::from(band.fill[3])])?;
                w.byte(band.circle.into())?;
                w.byte(band.path.into())?;
                w.byte(band.changing_level.into())?;
                if let Some((start, duration)) = band.cycle {
                    w.byte(1)?;
                    w.floats(&[start, duration])?;
                } else {
                    w.byte(0)?;
                }
            }
            if let Some((start, curve, end)) = voice.spring
                && let loom_motion::CurveKind::Spring { damping, .. } = curve.kind
            {
                w.floats(&[start, damping, end])?;
            }
        }
        [Input::Text("pressScale"), Input::Int(node), Input::Int(name)] => {
            let at = resolve(page, node, name)?;
            let layout = page.snapshot().ok()?.layout;
            let (scale, start) = layout.press_scale(layout.element(at as usize)?)?;
            w.floats(&[scale.from, scale.to, start, loom_motion::PRESS_DURATION])?;
            w.floats(&loom_motion::PressScale::SPRING)?;
        }
        [Input::Text("revealRow"), Input::Text(name), scale, Input::Bool(animated), Input::Bool(flash)] => {
            w.byte(page.reveal_row(name, number(scale)?, animated, flash).into())?;
        }
        [Input::Text("revealMotions")] => {
            let motions = page.snapshot().ok()?.layout.reveal_flights().collect::<Vec<_>>();
            w.count(motions.len())?;
            for (name, flight) in motions {
                let curve = flight.curve();
                let spring = match curve.kind {
                    loom_motion::CurveKind::Spring { spring_duration, .. } => spring_duration,
                    loom_motion::CurveKind::Bezier(_) => 0.,
                    _ => -1.,
                };
                let (start, end) = (flight.start(), flight.end());
                w.string(name)?;
                w.floats(&[flight.to, flight.place(start), flight.residual(start), flight.residual(end), curve.duration, spring])?;
            }
        }
        [Input::Text("revealReady"), Input::Text(name)] => w.byte(page.reveal_ready(name).into())?,
        [Input::Text("revealLocation"), Input::Text(name), scroll] if !name.is_empty() => {
            let scroll = match scroll {
                Input::Null => u32::MAX,
                _ => integer::<u32>(scroll)?,
            };
            let instance = page.named_instance(name)?;
            let snapshot = page.snapshot().ok()?;
            let (frame, offset) = snapshot.layout.reveal_location(instance, scroll)?;
            let instances = snapshot.session.instances();
            let node = instances.get(instance as usize)?.node.0;
            let ordinal = crate::mac_display::name(instances, instance as usize);
            w.floats(&[frame.x, frame.y, frame.width, frame.height, offset])?;
            w.u32(node)?;
            w.u32(ordinal)?;
        }
        [Input::Text("revealFlash"), Input::Text(name)] => {
            let at = page.named_instance(name)?;
            let snapshot = page.snapshot().ok()?;
            let (frame, card) = snapshot.layout.reveal_flash(at)?;
            w.floats(&[frame.x, frame.y, frame.width, frame.height])?;
            if let Some((host, bounds)) = card {
                let items = snapshot.session.instances();
                w.u32(items.get(host as usize)?.node.0)?;
                w.u32(crate::mac_display::name(items, host as usize))?;
                w.floats(&[bounds.x, bounds.y])?;
            }
        }
        [Input::Text("namedGlass"), Input::Text(name)] if !name.is_empty() => {
            let s = page.snapshot().ok()?;
            for (at, item) in s.session.instances().iter().enumerate() {
                if item.properties.slice(s.session.properties())?.iter().any(|p| p.key == 87)
                    && let Some(element) = s.layout.element(at)
                    && s.layout.id(s.session, element) == name
                {
                    w.put(&item.identity.0.to_le_bytes())?;
                }
            }
        }
        [Input::Text("namedLayer"), key] => {
            let at = match key {
                Input::Text(name) => page.named_instance(name)?,
                Input::List([generation, revision, identity, offset]) => {
                    let snapshot = page.snapshot().ok()?;
                    let root = row_scope(&snapshot, id, Input::List(&[*generation, *revision, *identity]), reason)??;
                    let at = root.checked_add(integer::<u32>(*offset)?)?;
                    if at != root && !snapshot.layout.is_inside(snapshot.layout.element(at as usize)?, snapshot.layout.element(root as usize)?) { return None }
                    at
                }
                _ => row_scope(&page.snapshot().ok()?, id, key, reason)??,
            } as usize;
            let items = page.snapshot().ok()?.session.instances();
            let item = items.get(at)?;
            w.put(&item.identity.0.to_le_bytes())?;
            w.u32(item.node.0)?;
            w.u32(crate::mac_display::name(items, at))?;
        }
        [Input::Text("flightKnown"), Input::Text(name)] => super::flights::known(&page.snapshot().ok()?, name, &mut w)?,
        [Input::Text("flightSource"), Input::Text(name)] |
        [Input::Text("flightSource"), Input::Text(name), Input::Text("mount")] => super::flights::source(&page.snapshot().ok()?, name, request.len() == 3, &mut w)?,
        [Input::Text("flightCovers"), Input::List(ids)] => super::flights::covers(&page.snapshot().ok()?, ids, &mut w)?,
        [Input::Text("flightRoute"), Input::Int(id)] |
        [Input::Text("flightRoute"), Input::Int(id), Input::Text("mount")] => super::flights::route(&page.snapshot().ok()?, id as u64, request.len() == 3, &mut w)?,
        [Input::Text("adjustStep"), Input::Int(id), Input::Int(direction @ (-1 | 1))] => {
            match page.adjust_step(id as u64, direction as i32)? {
                Input::Int(index) => w.count(usize::try_from(index).ok()?)?,
                Input::Double(value) => w.floats(&[value])?,
                _ => return None,
            }
        }
        [Input::Text("stepThumb"), Input::Int(id), now] => {
            let now = number(now).filter(|time| time.is_finite())?;
            if let Some((position, wake)) = page.step_thumb(id as u64, now) {
                w.floats(&[position])?;
                if let Some(wake) = wake { w.floats(&[wake])? }
            }
        }
        [Input::Text("turnScrollBar"), Input::Int(id), target, now, ref rest @ ..] => {
            use loom_runtime::page::AccessAction;
            let animated = match rest {
                [] => true,
                [Input::Bool(animated)] => *animated,
                _ => return None,
            };
            let action = match target {
                Input::Text("increment") => AccessAction::Increment,
                Input::Text("decrement") => AccessAction::Decrement,
                value => AccessAction::ScrollTo(number(value).filter(|v| v.is_finite())?),
            };
            if !page.turn_told(id as u64, action, number(now)?, animated, &mut live.metrics).ok()? { return None }
            w.byte(1)?;
        }
        [Input::Text("searchState"), way, x, y] => {
            let field = row_ways::rows(page, &[way])?.pop()??;
            let point = Point { x: number(x)?, y: number(y)? };
            w.byte(page.search_clears(field, point, live.surface.grid.factor).ok()?.into())?;
        }
        [Input::Text("tokenRect"), way, Input::Int(id)] => {
            let field = row_ways::rows(page, &[way])?.pop()??;
            if let Some(frame) = page.snapshot().ok()?.layout.token_rect(field, id) {
                w.floats(&[frame.x, frame.y, frame.width, frame.height])?;
            }
        }
        [Input::Text("tokenAt"), way, x, y] => {
            let field = row_ways::rows(page, &[way])?.pop()??;
            let s = page.snapshot().ok()?;
            let point = Point { x: number(x)?, y: number(y)? };
            let instance = s.layout.mounted_instance(field)?;
            if let Some((token, clears)) = s.layout.token_at(s.session, instance, point).ok()? {
                w.byte(clears.into())?;
                if !s.session.protected_ancestor(instance) {
                    w.u64(token.id as u64)?;
                }
            }
        }
        [Input::Text("tokenFocus"), way, selected] => {
            let field = match way {
                Input::Null => None,
                _ => Some(row_ways::rows(page, &[way])?.pop()??),
            };
            let index = match selected { Input::Null => None, _ => Some(integer(selected)?) };
            page.host_token_focus(field, index)?;
            w.byte(1)?;
        }
        [Input::Text("tokenEdit"), way, Input::Text(text)] => {
            let field = row_ways::rows(page, &[way])?.pop()??;
            page.host_token_edit(field, text)?;
            w.byte(1)?;
        }
        [Input::Text("spelling"), Input::Int(number)] => {
            let id = loom_runtime::identity::InstanceId(number as u64);
            let snapshot = page.snapshot().ok()?;
            snapshot.layout.spelling_element(snapshot.session, id).ok()??;
            live.spelling.iter().find(|field| field.identity == id)?.describe(&mut w)?;
        }
        [Input::Text("scrollPathPage"), ref offset @ ..] => {
            let offset = match offset {
                [] => None,
                [Input::Null] => Some(None),
                &[offset] => Some(Some(number(offset)?)),
                _ => return None,
            };
            page.follow_other_page(offset).ok()?;
            w.byte(1)?;
        }
        [Input::Text("slideRows"), Input::List(slides)] => {
            let (mut ways, mut moves) = (Vec::with_capacity(slides.len()), Vec::with_capacity(slides.len()));
            for &slide in slides {
                let Input::List(&[way, offset, fades, height, start, seconds, Input::Text(curve)]) = slide else { return None };
                ways.push(way);
                moves.push(loom_runtime::display::RowSlide {
                    offset: match offset {
                        Input::Null => None,
                        Input::List(&[x, y]) => Some([number(x)?, number(y)?]),
                        _ => return None,
                    },
                    fades: integer::<u8>(fades)? != 0,
                    height: match height {
                        Input::Null => None,
                        height => Some(number(height)?),
                    },
                    start: number(start)?,
                    curve: loom_motion::Curve::named(curve, number(seconds)?, 0.),
                });
            }
            let rows = row_ways::rows(page, &ways)?;
            page.slide_rows(rows.into_iter().zip(moves).filter_map(|(row, slide)| Some((row?, slide))));
            w.byte(1)?;
        }
        [Input::Text("glassPresses"), way @ Input::List(_), time] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            let time = number(time)?;
            if !time.is_finite() { return None; }
            w.floats(&page.glass_press_pose(id, time)?)?;
        }
        [Input::Text("glassPresses"), Input::List(presses)] => {
            let mut ways = Vec::with_capacity(presses.len());
            let mut poses = Vec::with_capacity(presses.len());
            for &press in presses {
                let Input::List(&[way, x, y, right, down, ref track @ ..]) = press else { return None };
                let pose = [number(x)?, number(y)?, number(right)?, number(down)?];
                if !pose.iter().all(|&v| (v as f32).is_finite()) { return None; }
                ways.push(way);
                let spring = match *track {
                    [] => None,
                    [start, Input::Bool(lift)] => Some((number(start).filter(|t| t.is_finite())?, lift)),
                    _ => return None,
                };
                poses.push((pose, spring));
            }
            let ids = row_ways::rows(page, &ways)?;
            page.forward_glass_presses(ids.into_iter().zip(poses).filter_map(|(id, (pose, spring))| Some((id?, pose, spring))));
            w.byte(1)?;
        }
        [Input::Text("drafts"), Input::List(drafts)] => {
            let pairs = drafts.iter().map(|&draft| match draft {
                Input::List(&[place, Input::Text(text)]) => Some((place, text)),
                _ => None,
            }).collect::<Option<Vec<_>>>()?;
            let ways = pairs.iter().map(|pair| pair.0).filter(|place| matches!(place, Input::List(_))).collect::<Vec<_>>();
            let mut found = row_ways::rows(page, &ways)?.into_iter();
            let drafts = pairs.into_iter().filter_map(|(place, text)| {
                let field = match place {
                    Input::Text(name) => DraftField::Named(name.to_owned()),
                    _ => DraftField::Nameless(found.next()??),
                };
                Some(Draft {
                    field,
                    text: text.to_owned(),
                    search_binding: None,
                    search_binding_stale: false,
                })
            }).collect();
            page.take_drafts(drafts);
            w.byte(1)?;
        }
        [Input::Text("secretField"), Input::Text(name)] => {
            let text = page.secret_text(name)?;
            w.count(text.len())?;
            w.put(text.as_bytes())?;
        }
        [Input::Text("secretField"), Input::Text(name), Input::Text(text)] => {
            w.byte(page.write_secret_text(name, text).ok()?.into())?;
        }
        [Input::Text("tokenField"), Input::Int(id)] => {
            let id = loom_runtime::identity::InstanceId(id as u64);
            let is_focused = page.focused_identity() == Some(id);
            let s = page.snapshot().ok()?;
            let instance = s.layout.mounted_instance(id)?;
            let text = s.layout.content(s.session, instance).ok()?.0;
            let text = s.layout.active_field(instance).map_or(text.as_str(), |active| active.edit.text());
            if let Some(state) = s.layout.search_state(instance) {
                let editor = state.layout.input();
                let flags = [state.enabled, is_focused, !state.search.text, false, state.search.shows_text()];
                w.byte(flags.iter().enumerate().fold(0, |all, (bit, &on)| all | u8::from(on) << bit))?;
                w.u32(0)?;
                for _ in 0..2 { w.floats(&[editor.x, editor.y, editor.width, editor.height])?; }
                w.floats(&[0.])?;
                w.string(text)?;
                w.count(0)?;
                return Some(w.0);
            }
            let state = s.layout.token_state(instance)?;
            let shakes = s.display.drawing().and_then(|scene| scene.token_field(instance)).map_or(0, |field| field.shakes);
            let lifted = |area: Frame| Frame { y: area.y - state.offset, ..area };
            let editor = lifted(state.editor);
            let left = editor.x.max(0.);
            let top = editor.y.max(0.);
            let width = (editor.x + editor.width).min(state.size.width) - left;
            let height = (editor.y + editor.height).min(state.size.height) - top;
            let visible = if width > 0. && height > 0. { [left, top, width, height] } else { [0.; 4] };
            let flags = [
                state.enabled,
                is_focused,
                state.chips.is_empty() && state.is_empty,
                state.content > state.size.height,
            ];
            w.byte(flags.iter().enumerate().fold(0, |all, (bit, &on)| all | u8::from(on) << bit))?;
            w.u32(shakes)?;
            w.floats(&[editor.x, editor.y, editor.width, editor.height])?;
            w.floats(&visible)?;
            w.floats(&[state.content])?;
            w.string(text)?;
            w.count(state.chips.len())?;
            for chip in &state.chips {
                let frame = lifted(chip.frame);
                w.u64(chip.id as u64)?;
                w.string(chip.title)?;
                w.floats(&[frame.x, frame.y, frame.width, frame.height])?;
                w.byte(u8::from(chip.chosen) | u8::from(chip.failed) << 1)?;
            }
        }
        [Input::Text("codeField"), Input::Int(id)] => {
            let state = page.code_state(loom_runtime::identity::InstanceId(id as u64)).ok()??;
            w.count(state.cells.len())?;
            for cell in state.cells {
                w.byte(cell.unwrap_or(u8::MAX))?;
            }
            w.byte(state.focused.map_or(u8::MAX, |cell| cell as u8))?;
        }
        [Input::Text("timePicker"), Input::Int(id)] => {
            let state = live.page.time_state(loom_runtime::identity::InstanceId(id as u64), &mut live.metrics).ok()??;
            w.count(state.fields.len())?;
            for (value, f) in state.fields {
                w.put(&value.to_le_bytes())?;
                w.floats(&[f.x, f.y, f.width, f.height])?;
            }
            w.byte(state.focused.map_or(u8::MAX, |field| field as u8))?;
        }
        [Input::Text("timePicker"), Input::Int(id), x, y] => {
            let point = Point { x: number(x)?, y: number(y)? };
            let field = live.page.time_field_at(loom_runtime::identity::InstanceId(id as u64), point, &mut live.metrics).ok()??;
            w.byte(field.map_or(u8::MAX, |field| field as u8))?;
        }
        [Input::Text("forgetCode"), Input::Int(id)] => {
            w.byte(page.forget_code(loom_runtime::identity::InstanceId(id as u64)).into())?;
        }
        [Input::Text("revealFocus" | "restoreScroll")] => {
            page.reveal_focus_next();
            w.byte(1)?;
        }
        [Input::Text("ring"), way] => {
            let id = match way {
                Input::Null => None,
                way => Some(row_ways::rows(page, &[way])?.pop()??),
            };
            w.byte(page.ring(id).ok()?.into())?;
        }
        [Input::Text("switchSide"), way, side] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            if let Input::Bool(side) = side {
                page.turn_switch(id, side).ok()?;
            }
            w.byte(page.switch_side(id)?.into())?;
        }
        [Input::Text("watchRow"), way] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            page.watch_leaving_row(id);
            w.put(&id.0.to_le_bytes())?;
        }
        [Input::Text("landMotions"), Input::List(ways)] => {
            let ids = row_ways::rows(page, ways)?;
            page.land_motions(ids.into_iter().flatten());
            w.byte(1)?;
        }
        [Input::Text("conceal"), Input::List(hidden), Input::List(lifting)] => {
            let hidden = row_ways::rows(page, hidden)?;
            let lifting = row_ways::rows(page, lifting)?;
            w.byte(page.place_flights(hidden.into_iter().flatten(), lifting.into_iter().flatten(), [0.; 2], Vec::new()).into())?;
        }
        [Input::Text("conceal"), Input::List(hidden), deck @ Input::Int(_), x, y, now] => {
            let hidden = row_ways::rows(page, hidden)?.into_iter().flatten().collect();
            let (slide, now) = ([number(x)?, number(y)?], number(now)?);
            if !slide.iter().all(|x| x.is_finite()) { return None; }
            FlightDeck::find(deck)?.with(|flights| flight_deck::place(flights, page, hidden, slide, now, &mut w))?;
        }
        [Input::Text("standIns"), deck, now] => {
            let now = number(now)?;
            FlightDeck::find(deck)?.with(|flights| flight_deck::stand_ins(flights, page, None, now, &mut w))?;
        }
        [Input::Text("standIns"), deck, now, Input::List(states)] => {
            let now = number(now)?;
            FlightDeck::find(deck)?.with(|flights| flight_deck::judge(flights, page, states, now, &mut w))?;
        }
        [Input::Text("conceal"), Input::List(ways)] => {
            let ids = row_ways::rows(page, ways)?;
            w.byte(page.conceal(ids.into_iter().flatten()).into())?;
        }
        [Input::Text("hold"), way, time] => {
            let id = match way {
                Input::Null => None,
                way => row_ways::rows(page, &[way])?.pop()?,
            };
            page.hold_for_host(id, number(time)?).ok()?;
            w.byte(1)?;
        }
        [Input::Text("movedByReveal"), Input::Int(scroll)] => {
            w.byte(page.moved_by_reveal(loom_runtime::identity::InstanceId(scroll as u64)).into())?;
        }
        [Input::Text("keepOffset"), Input::Int(scroll)] => {
            page.keep_offset(loom_runtime::identity::InstanceId(scroll as u64));
            w.byte(1)?;
        }
        [Input::Text("structuralAnimation"), duration] => {
            page.set_structural_animation(number(duration)?.max(0.));
            w.byte(1)?;
        }
        [Input::Text("followPointer")] => {
            page.follow_pointer();
            w.byte(1)?;
        }
        [Input::Text("skipEntrances")] => {
            page.skip_next_entrances();
            w.byte(1)?;
        }
        [Input::Text("bodyLayout"), Input::Text(name)] => {
            let at = page.named_instance(name)?;
            let f = page.unposed_frame(at).ok()?;
            w.floats(&[f.x, f.y, f.width, f.height])?;
        }
        [Input::Text("bodyHidden"), way] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            w.byte(page.snapshot().ok()?.display.drawing()?.broken_body(id).into())?;
        }
        [Input::Text("bodyCamera"), way] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            w.floats(&page.snapshot().ok()?.display.drawing()?.body_camera(id)?)?;
        }
        [Input::Text("bodyPose"), way] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            w.floats(&page.snapshot().ok()?.display.drawing()?.body_pose(id)?)?;
        }
        [Input::Text("gameRunning")] => {
            let snapshot = page.snapshot().ok()?;
            w.byte((snapshot.session.scene_moving() || snapshot.display.drawing()?.physics_stats()?.5).into())?;
        }
        [Input::Text("p2d.keys"), ref args @ ..] => {
            return super::scene_keys::command(page.snapshot().ok()?, "p2d.keys", args);
        }
        [Input::Text("gameKey"), ref args @ ..] => {
            let reply = super::scene_keys::named(page.snapshot().ok()?, args)?;
            if reply.first() == Some(&1) && matches!(args, [_, Input::Int(flags)] if flags & i64::from(loom_runtime::controls::held_keys::REPEAT) == 0) {
                page.show_rows_again();
            }
            return Some(reply);
        }
        [Input::Text("confetti"), Input::Text(name)] => {
            let at = page.named_instance(name)? as usize;
            let s = page.snapshot().ok()?;
            if loom_runtime::controls::field_capture::protected_ancestor(s.session, at) { return None; }
            let (total, colors) = s.display.drawing()?.confetti(s.session.instances().get(at)?.identity)?;
            w.count(total)?;
            w.count(colors.len())?;
            for rgb in colors { w.count(rgb as usize)?; }
        }
        [Input::Text("physicalLetters"), Input::Text(name)] => {
            let at = page.named_instance(name)? as usize;
            let s = page.snapshot().ok()?;
            if loom_runtime::controls::field_capture::protected_ancestor(s.session, at) { return None; }
            let shown = s.layout.physical_letters(s.layout.element(at)?)?;
            w.count(shown.letters.len())?;
            for letter in &shown.letters {
                let f = letter.frame;
                w.floats(&[f.x, f.y, f.width, f.height])?;
            }
        }
        [Input::Text("letterStats")] => {
            let s = page.snapshot().ok()?;
            if loom_runtime::controls::field_capture::protected_page(s.session) { return None; }
            let (sets, bodies) = s.display.drawing()?.letter_stats()?;
            w.count(sets)?;
            w.count(bodies)?;
        }
        [Input::Text("physicsStats")] => {
            let (worlds, bodies, steps, updates, held, active) = page.snapshot().ok()?.display.drawing()?.physics_stats()?;
            w.count(worlds)?;
            w.count(bodies)?;
            w.u64(steps as u64)?;
            w.u64(updates)?;
            w.byte(held.into())?;
            w.byte(active.into())?;
        }
        [Input::Text("physicsPointer"), phase, x, y] => {
            super::write_pointer(&mut w, page, integer(phase)?, number(x)?, number(y)?)?;
        }
        [Input::Text("movingOffset"), Input::Text(name)] => {
            let at = page.named_instance(name)?;
            let snapshot = page.snapshot().ok()?;
            if loom_runtime::controls::field_capture::protected_ancestor(snapshot.session, at as usize) { return None; }
            let layout = snapshot.layout;
            w.floats(&layout.moving_offset_delta(layout.element(at as usize)?))?;
        }
        [Input::Text("shownIndicator"), way] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            w.floats(&[page.indicator_strength(id)?])?;
        }
        [Input::Text("pointerPose"), way] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            w.floats(&page.pointer_pose(id)?)?;
        }
        [Input::Text("pointerFlags")] => {
            let (frozen, suspended) = page.pointer_flags();
            w.byte(u8::from(frozen) | (u8::from(suspended) << 1))?;
        }
        [Input::Text("pointerTransform"), ref args @ ..] => {
            use loom_runtime::page::PointerTransform;
            let action = match args {
                [] => PointerTransform::Frame,
                [Input::Text("roll"), Input::Text(name), roll] => PointerTransform::Roll(name, number(*roll)?),
                [Input::Text("freeze"), Input::Bool(value)] => PointerTransform::Freeze(*value),
                [Input::Text("suspend"), Input::Bool(value)] => PointerTransform::Suspend(*value),
                [Input::Text("reset")] => PointerTransform::Reset,
                _ => return None,
            };
            let (changed, moving) = page.pointer_transform(action);
            w.byte(u8::from(changed) | (u8::from(moving) << 1))?;
        }
        [Input::Text("shownOpacity"), way] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            w.put(&page.shown_opacity(id)?.to_le_bytes())?;
        }
        [Input::Text("shownShaderFrames"), way] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            w.u64(page.shown_shader_frames(id))?;
        }
        [Input::Text("gradientSpaces"), Input::Int(version), Input::List(spaces)] => {
            let asker = live.metrics.hosted.as_ref()?.asker;
            let spaces = spaces.iter().map(|&space| {
                let Input::List(&[Input::Text(name), offset, Input::Int(generation)]) = space else { return None };
                Some((name, number(offset).filter(|y| y.is_finite())?, generation))
            }).collect::<Option<Vec<_>>>()?;
            page.set_gradient_spaces(version, spaces, move |name, points| asker.gradient_colors(name, points));
            w.byte(1)?;
        }
        [Input::Text("fadeRow"), Input::Int(id), x, y, start, seconds] => {
            let id = loom_runtime::identity::InstanceId(id as u64);
            page.fade_leaving_row(id, [number(x)?, number(y)?], number(start)?, number(seconds)?);
            w.byte(1)?;
        }
        [Input::Text("dropRows"), Input::List(ids)] => {
            let ids = ids.iter().map(|&id| match id {
                Input::Int(id) => Some(loom_runtime::identity::InstanceId(id as u64)),
                _ => None,
            }).collect::<Option<Vec<_>>>()?;
            page.drop_leaving_rows(ids);
            w.byte(1)?;
        }
        [Input::Text("uncover"), Input::List(texts)] => {
            let (mut ways, mut times) = (Vec::with_capacity(texts.len()), Vec::with_capacity(texts.len()));
            for &text in texts {
                let Input::List(&[way, since]) = text else { return None };
                ways.push(way);
                times.push(match since {
                    Input::Null => None,
                    since => Some(number(since)?),
                });
            }
            for (id, since) in row_ways::rows(page, &ways)?.into_iter().zip(times) {
                w.byte(match id {
                    Some(id) => page.uncover_text(id, since).ok()?.into(),
                    None => 0,
                })?;
            }
        }
        [Input::Text("raiseInScrolls"), Input::List(planes), Input::List(presented)] => {
            let planes = planes.chunks(2).map(|plane| match *plane {
                [Input::Int(0), Input::Int(id)] => Some(super::raised::Over::Scroll(loom_runtime::identity::InstanceId(id as u64))),
                [Input::Int(1), Input::Int(id)] => Some(super::raised::Over::Part(loom_runtime::identity::InstanceId(id as u64))),
                _ => None,
            }).collect::<Option<Vec<_>>>()?;
            let presented = super::interaction::missed_layers(presented)?;
            w.byte(super::raised::draw_in(page, &live.raised, &planes, &presented)?.into())?;
        }
        [Input::Text("found"), Input::List(marks)] => {
            let marks = marks.iter().map(|&mark| found_mark(mark)).collect::<Option<Vec<_>>>()?;
            let ways = marks.iter().map(|mark| mark.0).collect::<Vec<_>>();
            let rows = row_ways::rows(page, &ways)?;
            let marks = rows.into_iter().zip(marks).filter_map(|(row, (_, color, frames))| {
                Some(FoundMark { instance: instance(page, row?.0 as i64)?, frames, color })
            }).collect::<Vec<_>>();
            page.mark_found(&marks);
            w.byte(1)?;
        }
        [Input::Text("captureMoves"), slot, field, Input::List(keys), Input::Bool(enters)] => {
            live.moves.capture(page, slot, field, keys, enters, &mut w)?;
        }
        [Input::Text("presentMoves"), Input::Bool(throughout), Input::Bool(offscreen)] => {
            live.moves.present(page, throughout, offscreen, &mut w)?;
        }
        [Input::Text("textDrop"), x, y] => {
            let hit = page.text_drop_at(Point { x: number(x)?, y: number(y)? }).ok()??;
            let identity = page.snapshot().ok()?.session.instances().get(hit.instance as usize)?.identity;
            let taken = page.takes_dropped(hit.instance, loom_runtime::controls::drops::DropKinds::TEXT);
            if !taken && !page.search_clears(identity, hit.point, live.surface.grid.factor).ok()? {
                w.byte(1)?;
            }
        }
        [Input::Text("fieldAt"), Input::Int(kind), x, y] => {
            let point = Point { x: number(x)?, y: number(y)? };
            w.put(&page.field_at(u8::try_from(kind).ok()?, point).ok()??.to_le_bytes())?;
        }
        [Input::Text("fieldTakesPress"), x, y] => {
            let (route, _) = live.pointer_target(Point { x: number(x)?, y: number(y)? }, true, false)?;
            if let loom_runtime::controls::page::PointerRoute::Editor(field) = route {
                w.u64(live.page.snapshot().ok()?.session.instances().get(field as usize)?.identity.0)?;
            }
        }
        [Input::Text("wheelHandler"), x, y, slid, distance] => {
            let index = page.wheel_handler(Point { x: number(x)?, y: number(y)? }, slide(slid, distance)?).ok()??;
            w.u64(super::element_name(page, index)?)?;
        }
        [Input::Text("swipeHandler"), x, y, slid, distance] => {
            let index = page.swipe_target(Point { x: number(x)?, y: number(y)? }, false, slide(slid, distance)?).ok()??;
            w.u64(super::element_name(page, index)?)?;
        }
        [Input::Text("pinchHandler"), x, y, Input::Bool(rotate), slid, distance] => {
            let kind = if rotate { loom_runtime::controls::batch::Pinch::Rotate } else { loom_runtime::controls::batch::Pinch::Magnify };
            let index = page.pinch_handler(kind, Point { x: number(x)?, y: number(y)? }, slide(slid, distance)?).ok()??;
            w.u64(super::element_name(page, index)?)?;
        }
        [Input::Text("wheelBlocked"), x, y, Input::Bool(paging), slid, distance] => {
            w.byte(page.wheel_blocked(Point { x: number(x)?, y: number(y)? }, paging, slide(slid, distance)?).ok()?.into())?;
        }
        [Input::Text("wheelHit"), x, y, Input::Bool(horizontal), Input::Bool(bounce), slid, distance] => {
            let point = match (x, y) {
                (Input::Null, Input::Null) => None,
                _ => {
                    let (x, y) = (number(x)?, number(y)?);
                    (x.is_finite() && y.is_finite()).then_some(Point { x, y })
                }
            };
            let found = page.wheel_hit(point, horizontal, bounce, slide(slid, distance)?).ok()??;
            w.u32(found)?;
        }
        [Input::Text("wheelTargets"), x, y, dx, dy, ref flags @ ..] => {
            let point = Point { x: number(x)?, y: number(y)? };
            let mut swipe = None;
            let paging = match flags {
                [] => None,
                &[id, Input::Bool(locked), Input::Bool(precise), ref row @ ..] => {
                    swipe = match row {
                        [] | [Input::Null] => None,
                        &[Input::Bool(row)] => Some(row),
                        _ => return None,
                    };
                    let owner = match id {
                        Input::Null => None,
                        Input::Int(id) => Some(loom_runtime::identity::InstanceId(id as u64)),
                        _ => return None,
                    };
                    Some(loom_runtime::controls::batch::PagerInput { owner, locked, precise })
                }
                _ => return None,
            };
            let (dx, dy) = (number(dx)?, number(dy)?);
            let mut turn = page.wheel_targets(point, dx, dy, paging).ok()?;
            let room = super::interaction::field_room(page);
            turn.tokens |= wheel_turns_field(dx, dy) && page.wheel_is_over_field(room, point).ok()?;
            let swiped = match swipe {
                Some(row) if turn.pager.is_some() => {
                    row && page.swipe_target(point, true, None).ok()?.is_some() || page.swipe_target(point, false, None).ok()?.is_some()
                }
                _ => false,
            };
            let snapshot = page.snapshot().ok()?;
            let items = snapshot.session.instances();
            for target in turn.targets {
                let id = target.and_then(|i| items.get(i as usize)).map_or(u64::MAX, |e| e.identity.0);
                w.put(&id.to_le_bytes())?;
            }
            w.put(&[u8::from(turn.tokens)])?;
            if let Some(pager) = turn.pager {
                w.byte(u8::from(pager.consumed) | u8::from(pager.locked) << 1 | u8::from(swiped) << 2)?;
                w.u64(pager.owner.map_or(u64::MAX, |id| id.0))?;
                for step in pager.steps {
                    w.u64(items.get(step.instance as usize)?.identity.0)?;
                    w.floats(&[step.offset])?;
                }
            }
        }
        [Input::Text("scrollsAt"), x, y] => {
            let room = super::interaction::field_room(page);
            let at = page.scrolls_at(Point { x: number(x)?, y: number(y)? }, room).ok()?;
            w.byte(u8::from(at.wheel) | u8::from(at.touch) << 1 | u8::from(at.settled == Some(false)) << 2 | u8::from(at.settled == Some(true)) << 3)?;
        }
        [Input::Text("hostTargets"), x, y, handler, Input::List(missed), ref capture @ ..] => {
            let handler = match handler {
                Input::Null => None,
                Input::Int(id) => Some(loom_runtime::identity::InstanceId(id as u64)),
                _ => return None,
            };
            let point = Point { x: number(x)?, y: number(y)? };
            let (captured, only) = match capture {
                [] => (&[][..], false),
                &[Input::List(ids), Input::Bool(only)] => (ids, only),
                _ => return None,
            };
            let targets = if only { super::pointer::Targets::default() } else {
                super::pointer::targets(page, point, handler, &super::interaction::missed_layers(missed)?)?
            };
            w.u64(targets.bar.map_or(u64::MAX, |id| id.0))?;
            w.u32(targets.planes)?;
            for &id in captured {
                let Input::Int(id) = id else { return None };
                let view = page.snapshot().ok()?;
                let Some(at) = view.layout.mounted_instance(loom_runtime::identity::InstanceId(id as u64)) else { continue };
                if view.session.instances()[at as usize].kind != Kind::Media as u8 { continue }
                if let Some(local) = page.text_point(point, at) {
                    w.u64(id as u64)?;
                    w.byte(8 | 16)?;
                    w.floats(&[local.x, local.y])?;
                }
            }
            for child in targets.children {
                let pinned = page.pin_scroll().is_some_and(|pins| {
                    let items = page.session().instances();
                    let mut at = Some(child.hit.instance);
                    while let Some(item) = at.and_then(|i| items.get(i as usize)) {
                        if pins.local.contains_key(&item.identity) { return true }
                        at = item.parent;
                    }
                    false
                });
                w.u64(child.id.0)?;
                w.byte(u8::from(child.wheel) | u8::from(child.blocks) << 1 | u8::from(child.busy) << 2 | u8::from(pinned) << 3)?;
                if pinned { w.floats(&[child.hit.point.x, child.hit.point.y])?; }
            }
        }
        [Input::Text(kind @ ("hitIDs" | "hitRows" | "hitTargets")), x, y, ref rest @ ..] => {
            let transforms = hit_poses(page, rest)?;
            let point = Point { x: number(x)?, y: number(y)? };
            page.visit_transformed_hits(point, &transforms, |hit, session, layout| {
                let at = hit.instance as usize;
                if kind != "hitIDs" {
                    let item = session.instances().get(at)?;
                    w.u64(item.identity.0)?;
                    if kind == "hitTargets" { w.u32(item.node.0)?; }
                    w.floats(&[hit.point.x, hit.point.y])?;
                } else {
                    let name = layout.id(session, layout.element(at)?);
                    if !name.is_empty() { w.string(&name)?; }
                }
                Some(())
            }).ok()?;
        }
        [Input::Text(kind @ ("hitDrag" | "hitStrip" | "hitPager" | "hitPress" | "hitPressOrTap")), x, y] => {
            let point = Point { x: number(x)?, y: number(y)? };
            if kind == "hitPager" && page.paging_blocked(point, None).ok()? {
                return None;
            }
            let hit = page.hit_target(point, |_, target| match kind {
                "hitDrag" => target.on_drag.is_some(),
                "hitPager" => target.scroll_policy.pager,
                "hitStrip" => !target.scroll_policy.pager && target.scroll.is_some_and(|s| s.horizontal && s.furthest > 1.),
                _ => !target.control.disabled && (target.on_press.is_some() || kind == "hitPressOrTap" && target.control.tap),
            }).ok()?;
            if kind == "hitPager" {
                w.u32(hit?.instance)?;
            } else if matches!(kind, "hitDrag" | "hitStrip") {
                w.byte(hit.is_some().into())?;
            } else {
                let at = hit?.instance;
                let session = page.snapshot().ok()?.session;
                w.u32(crate::mac_display::name(session.instances(), at as usize))?;
                host::append_target(session, at, &mut w.0)?;
            }
        }
        [Input::Text("control"), x, y] => {
            let point = Point { x: number(x)?, y: number(y)? };
            w.byte(page.control_hit(point).ok()?.is_some().into())?;
        }
        [Input::Text("takesClick"), x, y] => {
            w.byte(page.takes_click(Point { x: number(x)?, y: number(y)? }, false).ok()?.into())?;
        }
        [Input::Text(kind @ ("tap" | "menu" | "menuText")), x, y] => {
            let point = Point { x: number(x)?, y: number(y)? };
            let hit = match kind {
                "tap" => page.control_hit(point),
                _ => page.context_hit(point, kind == "menuText"),
            }.ok()??;
            write_hit(page, hit, &mut w, false)?;
        }
        [Input::Text(what @ ("inlineAction" | "concealed")), x, y] => {
            let point = Point { x: number(x)?, y: number(y)? };
            let (_, hit) = live.pointer_target(point, false, false)?;
            let hit = hit?;
            if what == "concealed" {
                (hit.press == Some(super::TextPress::Hidden)).then_some(())?;
                w.byte(1)?;
            } else {
                let action = hit.action()?;
                let rect = action.frame;
                w.count(action.index)?;
                w.floats(&[rect.x, rect.y, rect.width, rect.height])?;
                let frame = lent_frame(&mut live.page, hit.instance)?;
                write_lent_target(&live.page, hit.instance, frame, Loan::Action, &mut w)?;
            }
        }
        [Input::Text(name @ ("contextMenu" | "pageMenu")), x, y, Input::Bool(text_menu), ref args @ ..] => {
            let point = Point { x: number(x)?, y: number(y)? };
            let slide = match args {
                [] => None,
                &[scroll, distance] if name == "pageMenu" => slide(scroll, distance)?,
                _ => return None,
            };
            if name == "pageMenu" && Some(page.snapshot().ok()?.revision) != live.presented { *reason = Reason::Pending; return None }
            let (text, menu) = page.menu_hits(point, slide).ok()?;
            if name == "pageMenu" {
                let action = if slide.is_none() {
                    live.pointer_target(point, false, false)?.1.as_ref().is_some_and(|h| h.action().is_some())
                } else if let Some(hit) = text {
                    let s = page.snapshot().ok()?;
                    s.layout.text_spot(s.session, hit.instance, hit.point).ok()?.and_then(|spot| live.metrics.text_hit(&spot, s.session)).is_some_and(|h| h.action().is_some())
                } else { false };
                if action { return Some(vec![3]) }
            }
            if text_menu && text.is_some() { return Some(vec![1]) }
            let Some(hit) = menu else { return Some(vec![0]) };
            let page = &mut live.page;
            let Some(frame) = page.visible_frame(hit.instance, slide, None).ok()? else { return Some(vec![0]) };
            if point.x < frame.x || point.x >= frame.x + frame.width || point.y < frame.y || point.y >= frame.y + frame.height { return Some(vec![0]) }
            w.byte(2)?;
            write_hit_frame(page, hit, &mut w, true, frame)?;
        }
        [Input::Text("requestSegment"), Input::Int(id), index] => {
            page.request_segment(instance(page, id)?, integer(index)?)?;
        }
        [Input::Text("glassSegments"), Input::Text(id)] => {
            let at = page.named_instance(id)?;
            let snapshot = page.snapshot().ok()?;
            let scene = snapshot.display.drawing()?;
            let element = snapshot.layout.element(at as usize)?;
            let (titles, _) = snapshot.layout.segment_titles(element)?;
            let glass = scene.glass.iter().filter(|(_, style)| style.lens && scene.allows_lenses());
            w.u32(glass.clone().count().try_into().ok()?)?;
            w.byte(u8::from(loom_render::scene_lens::has_segment_size(titles) && glass.into_iter().any(|(range, _)| {
                scene.commands.get((range.start + range.count) as usize).is_some_and(|command| {
                    command.element == element && matches!(command.step, loom_runtime::display::Step::Control { kind: Kind::Segments, .. })
                })
            })))?;
        }
        [Input::Text("segmentInteraction"), Input::Text(id)] => {
            let at = page.named_instance(id)? as usize;
            let snapshot = page.snapshot().ok()?;
            let name = snapshot.session.instances().get(at)?.identity;
            let strip = snapshot.display.drawing()?.strip_state(name)?;
            w.byte(strip.tracking().into())?;
            w.byte(strip.lifted.into())?;
            w.floats(&[strip.scroll_offset, strip.layout.maximum])?;
        }
        [Input::Text("segmentSelection"), Input::Text(id)] => {
            let at = page.named_instance(id)? as usize;
            let snapshot = page.snapshot().ok()?;
            let name = snapshot.session.instances().get(at)?.identity;
            let (index, pill, moving) = snapshot.display.drawing()?.strip_selection(name)?;
            w.count(index.map_or(0, |i| i + 1))?;
            w.byte(moving.into())?;
            if let Some(frame) = pill {
                w.floats(&[frame.x, frame.y, frame.width, frame.height])?;
            }
        }
        [Input::Text("scrollsTitles"), way] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            let limit = page.snapshot().ok()?.display.drawing()?.strip_limit(id)?;
            w.byte((limit > 0.).into())?;
        }
        [Input::Text("segmentSlots"), way @ Input::List(_)] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            write_slots(&mut w, &page.strip_slots(id)?)?;
        }
        [Input::Text("segmentSlots"), Input::Text(id)] => {
            write_segments(page, page.named_instance(id)?, &mut w)?;
        }
        [Input::Text("segmentSlots"), Input::Int(identity)] => {
            let at = page.snapshot().ok()?.layout.mounted_instance(loom_runtime::identity::InstanceId(identity as u64))?;
            write_segments(page, at, &mut w)?;
        }
        [Input::Text("segmentSlots"), Input::Int(node), Input::Int(name)] => {
            let at = resolve(page, node, name)?;
            write_segments(page, at, &mut w)?;
        }
        [Input::Text("offscreen"), width] => {
            let width = number(width)?;
            let snapshot = page.snapshot().ok()?;
            let was = std::mem::take(&mut live.metrics.missing);
            let result = super::offscreen::inspect(snapshot.session, &mut live.metrics, &live.surface, width, &mut w);
            let missing = std::mem::replace(&mut live.metrics.missing, was);
            if missing { return None; }
            result?;
        }
        [Input::Text("invalidateLayout")] => page.invalidate_host_layout(),
        [Input::Text("hostElement"), way, width, height, Input::Bool(stale), ref origin @ ..] => {
            page.prepare_host_rows().ok()?;
            let identity = row_ways::rows(page, &[way])?.pop()??;
            let limit = |n: f64| if n < 0. { f64::INFINITY } else { n };
            let proposal = super::Size { width: limit(number(width)?), height: limit(number(height)?) };
            let origin = match origin {
                [] => None,
                &[x, y] => Some(Point { x: number(x).filter(|x| x.is_finite())?, y: number(y).filter(|y| y.is_finite())? }),
                _ => return None,
            };
            let before = page.snapshot().ok()?.layout.layout.measure_count;
            let (size, frame, ..) = page.host_element(&mut live.metrics, Some(identity), proposal, origin, stale).ok()?;
            let layout = page.snapshot().ok()?.layout;
            w.floats(&[size.width, size.height, frame.x, frame.y, frame.width, frame.height])?;
            w.count(layout.layout.measure_count.checked_sub(before)?)?;
        }
        [Input::Text(mode @ ("measure" | "measureHost")), width, ref rest @ ..] => {
            let limit = |n: f64| if n == -1. { Some(f64::INFINITY) } else { (n >= 0.).then_some(n) };
            let proposal = super::Size {
                width: limit(number(width)?)?,
                height: match rest.first() {
                    Some(value) => limit(number(*value)?)?,
                    None => f64::INFINITY,
                },
            };
            let mut surface = live.surface;
            match rest {
                [] | [_] => {}
                [_, resources, backing, factor, Input::Bool(rtl)] => {
                    surface.resources = integer(*resources)?;
                    surface.grid = super::Grid { backing: number(*backing)?, factor: number(*factor)? };
                    surface.right_to_left = *rtl;
                }
                _ => return None,
            }
            let before = page.snapshot().ok()?.layout.layout.measure_count;
            let mut settled = Vec::new();
            let size = live.metrics.proposal(page, &surface, proposal, (mode == "measureHost").then_some(&mut settled), reason)?;
            w.floats(&[size.width, size.height])?;
            if mode == "measureHost" {
                let snapshot = page.snapshot().ok()?;
                let layout = snapshot.layout;
                w.count(layout.layout.measure_count.checked_sub(before)?)?;
                for (element, old) in settled {
                    let frame = layout.layout.tree.n(element).frame;
                    if frame == old { continue; }
                    let index = layout.instance(element)? as usize;
                    w.count(index)?;
                    w.u32(snapshot.session.instances().get(index)?.node.0)?;
                    w.floats(&[frame.x, frame.y, frame.width, frame.height])?;
                }
            }
        }
        [Input::Text("cursor"), x, y, Input::Bool(buttons), Input::Bool(hidden), action,
            Input::Bool(link), Input::Bool(field), Input::Bool(selectable)] => {
            let action = match action {
                Input::Text(s) => Some(s),
                Input::Null => None,
                _ => return None,
            };
            let shape = loom_runtime::controls::hover::over_text(hidden, || action, || link, field, || selectable);
            let point = Point { x: number(x)?, y: number(y)? };
            let bar = page.scroll_bar_at(point).ok()?;
            w.string(match shape {
                Some(name) => name,
                None => page.cursor_at(point, buttons).ok()?.or(bar.map(|_| ""))?,
            })?;
            if let Some(bar) = bar {
                w.u32(bar)?;
            }
        }
        [Input::Text("pointer"), x, y, Input::Bool(buttons)] => {
            let point = Point { x: number(x)?, y: number(y)? };
            let (_, hit) = live.pointer_target(point, false, false)?;
            let text = hit.as_ref().and_then(super::text_hit::TextHit::cursor);
            let action = hit.as_ref().and_then(super::text_hit::TextHit::action);
            let previous = live.page.hovered_text_action();
            let changed = action.map_or(previous.is_some(), |a| !a.is_same(previous));
            let cursor = match text {
                Some(name) => Some(loom_runtime::controls::hover::cursor_kind(name)),
                None => live.page.cursor_kind_at(point, buttons).ok()?,
            };
            let (look, tooltip) = live.page.pointer_look(point).ok()?;
            let decides = hit.is_some_and(|h| matches!(h.press, Some(super::TextPress::Hidden | super::TextPress::Action(_))));
            w.byte(u8::from(!look.held && (look.changed || changed)) | (u8::from(decides) << 1) | (u8::from(look.left) << 2))?;
            w.u32(cursor.unwrap_or(u32::MAX))?;
            for id in [look.color, look.content, look.tooltip.map(|t| t.0)] {
                w.u64(id.map_or(u64::MAX, |id| id.0))?;
            }
            w.string(tooltip)?;
        }
        [Input::Text(kind @ ("textTarget" | "selectableTarget" | "markupTarget")), ref args @ ..] => {
            let (at, point) = match args {
                [x, y, rest @ ..] => {
                    let poses = hit_poses(page, rest)?;
                    let point = Point { x: number(*x)?, y: number(*y)? };
                    let hit = page.transformed_text_hit(point, &poses, |session, at, target| match kind {
                        "selectableTarget" => target.selectable,
                        "markupTarget" => session.instances()[at as usize].properties.slice(session.properties()).is_some_and(|props| {
                            use loom_runtime::model::Value;
                            const MARKDOWN: u16 = 67;
                            const SPANS: u16 = 125;
                            let last = |key| props.iter().rev().find(|p| p.key == key && p.action.is_none()).map_or(Value::Null, |p| p.value);
                            !matches!(last(SPANS), Value::Null) || match last(MARKDOWN) {
                                Value::Null | Value::Bool(false) => false,
                                Value::String(id) => session.values().string(id).is_ok_and(|mode| !mode.is_empty()),
                                _ => true,
                            }
                        }),
                        _ => true,
                    }).ok()??;
                    (hit.instance, Some(hit.point))
                }
                [Input::Int(identity)] => (instance(page, *identity)?, None),
                _ => return None,
            };
            let origin = page.control_frame(at).ok()?;
            let snapshot = page.snapshot().ok()?;
            let mut frame = snapshot.layout.text_spot(snapshot.session, at, point.unwrap_or_default()).ok()??.inner;
            if let Some(local) = point { w.floats(&[local.x - frame.x, local.y - frame.y])?; }
            frame.x += origin.x;
            frame.y += origin.y;
            write_lent_target(page, at, frame, Loan::Action, &mut w)?;
        }
        [Input::Text("text"), x, y] => {
            let point = Point { x: number(x)?, y: number(y)? };
            let hit = page.text_hit(point).ok()??;
            let snapshot = page.snapshot().ok()?;
            let item = snapshot.session.instances().get(hit.instance as usize)?;
            w.u32(item.node.0)?;
            w.floats(&[hit.point.x, hit.point.y])?;
        }
        [Input::Text("textLeaf"), Input::Int(node), Input::Text(id), Input::Int(row)] => {
            let at = if id.is_empty() {
                resolve(page, node, row.wrapping_add(1).wrapping_shl(12))?
            } else {
                page.named_instance(id)?
            };
            let snapshot = page.snapshot().ok()?;
            let item = snapshot.session.instances().get(at as usize)?;
            if i64::from(item.node.0) != node || Kind::from_code(item.kind) != Some(Kind::Text) {
                return None;
            }
            let element = snapshot.layout.element(at as usize)?;
            let mut bytes = Vec::new();
            host::element_into(&snapshot, at, None, &mut bytes)?;
            w.floats(&[snapshot.layout.text_frame_in_page(element).width])?;
            w.put(&bytes)?;
        }
        [Input::Text("keyboardFocus")] => {
            if let Some(id) = page.focused_identity() {
                let snapshot = page.snapshot().ok()?;
                let at = snapshot.layout.mounted_instance(id)?;
                let item = snapshot.session.instances().get(at as usize)?;
                if !hosted_editor(item.kind) {
                    w.u64(id.0)?;
                    w.u32(item.node.0)?;
                }
            }
        }
        [Input::Text("inputTarget"), Input::Int(index), Input::Int(identity)] => {
            let at = u32::try_from(index).ok()?;
            let session = page.snapshot().ok()?.session;
            if session.instances().get(at as usize)?.identity.0 != identity as u64 {
                return None;
            }
            write_target(session, at, &mut w)?;
        }
        [Input::Text("menuRows"), Input::Text(flags), x, y, Input::Bool(highlight)] => {
            let entries: Vec<_> = flags.bytes().map(|b| crate::menu::entry(b.wrapping_sub(64))).collect();
            let hit = page.menu_rows(&entries, Point { x: number(x)?, y: number(y)? }, highlight).ok()?;
            w.u32(hit.hovered.map_or(u32::MAX, |i| i as u32))?;
            w.u32(hit.highlighted.map_or(u32::MAX, |i| i as u32))?;
        }
        [Input::Text("menuGrowth"), x, y, width, height, menu_width, menu_height, radius, Input::Bool(still), closing] => {
            use loom_motion::{Rect, surface::{Menu, Morph}};
            let button = Rect::new(number(x)?, number(y)?, number(width)?, number(height)?);
            let menu = Rect::new(0., 0., number(menu_width)?, number(menu_height)?);
            if !(menu.width() > 0. && menu.height() > 0. && button.width() > 0. && button.height() > 0.) { *reason = Reason::Invalid; return None }
            let closing = if matches!(closing, Input::Null) { None } else { Some(number(closing)?) };
            let growth = Menu::new(Morph::new(button, menu, number(radius)?, Default::default(), false), 0, still, Default::default()).growth(closing);
            w.floats(&[growth.start, growth.seconds, growth.blur])?;
            for part in [&growth.button, &growth.panel, &growth.content] {
                w.count(part.len())?;
                for (name, values) in part {
                    w.string(name)?;
                    w.count(values.len())?;
                    w.floats(values)?;
                }
            }
        }
        [Input::Text("popoverAnchor"), Input::Text(name), scroll, distance, ref args @ ..] => {
            if name.is_empty() { *reason = Reason::Invalid; return None }
            let snapshot = page.snapshot().ok()?;
            let pressed = match args {
                [Input::Bool(true) | Input::Text("opening")] => page.activated(),
                _ => None,
            };
            let mut activation = None;
            if let Some(pressed) = pressed {
                *reason = Reason::Stale;
                let at = snapshot.layout.mounted_instance(pressed)?;
                let items = snapshot.session.instances();
                activation = std::iter::successors(Some(at), |&at| items.get(at as usize)?.parent)
                    .find(|&at| snapshot.layout.instance_has_id(snapshot.session, at, name).unwrap_or(false));
            }
            let opening = pressed.is_some() && matches!(args, [Input::Text("opening")]);
            if live.presented.is_none() || activation.is_none() && !opening && awaits_frame(live.presented, snapshot.revision, scroll) {
                *reason = Reason::Pending;
                return None;
            }
            let mut named = || {
                let at = unique(&snapshot, name, None, reason)?;
                Some((at, snapshot.layout.laid_instance(snapshot.session, at)?))
            };
            let (at, placed) = match args {
                [] | [Input::Null] => named()?,
                [Input::Text("opening")] => match activation {
                    Some(at) => (at, at),
                    None => named()?,
                },
                [Input::Bool(true)] => { *reason = Reason::Stale; let at = activation?; (at, at) }
                [Input::List([generation, Input::Int(identity)])] => {
                    *reason = Reason::Stale;
                    if integer::<u64>(*generation)? != id { return None }
                    let at = snapshot.layout.mounted_instance(loom_runtime::identity::InstanceId(*identity as u64))?;
                    if !snapshot.layout.instance_has_id(snapshot.session, at, name).ok()? { return None }
                    (at, at)
                }
                _ => return None,
            };
            if !args.is_empty() {
                w.u64(id)?;
                w.u64(snapshot.session.instances().get(at as usize)?.identity.0)?;
            }
            *reason = Reason::Absent;
            let f = page.visible_frame(placed, slide(scroll, distance)?, None).ok()??;
            w.floats(&[f.x, f.y, f.width, f.height])?;
        }
        [Input::Text("openingId")] => {
            let snapshot = page.snapshot().ok()?;
            let items = snapshot.session.instances();
            let pressed = page.activated().and_then(|pressed| snapshot.layout.mounted_instance(pressed));
            let mut above = std::iter::successors(pressed, |&at| items.get(at as usize)?.parent);
            let name = above.find_map(|at| {
                let name = snapshot.layout.id(snapshot.session, snapshot.layout.element(at as usize)?);
                (!name.is_empty()).then_some(name)
            });
            w.string(name.as_deref().unwrap_or(""))?;
        }
        [Input::Text("highlighted")] => {
            let snapshot = page.snapshot().ok()?;
            let layout = snapshot.layout;
            if let Some(at) = layout.highlighted() {
                let element = layout.element(at as usize)?;
                w.string(&layout.id(snapshot.session, element))?;
            }
        }
        [Input::Text("hoverMoves"), x, y, scroll, distance] => {
            let point = Point { x: number(x)?, y: number(y)? };
            w.byte(page.hover_moves(point, super::interaction::slide(scroll, distance)?).ok()?.into())?;
        }
        [Input::Text("tooltips"), x, y, width, height, scroll, distance] => {
            let clip = loom_runtime::model::Frame { x: number(x)?, y: number(y)?, width: number(width)?, height: number(height)? };
            let slide = match scroll {
                Input::Null => None,
                Input::Int(index) => Some((u32::try_from(index).ok()?, number(distance)?)),
                _ => return None,
            };
            let regions = page.slid_tooltip_regions(clip, slide).ok()?;
            w.count(regions.len())?;
            for region in regions {
                let f = region.rect;
                w.floats(&[f.x, f.y, f.width, f.height])?;
                w.string(&region.text)?;
            }
        }
        [Input::Text("holdsRow"), Input::Text(name)] => {
            let at = page.named_instance(name)?;
            let layout = page.snapshot().ok()?.layout;
            w.byte(layout.holds_row(layout.element(at as usize)?).into())?;
        }
        [Input::Text("physicsBudget"), Input::Int(actions), Input::Bool(focused), Input::Bool(visible), ref rest @ ..] => {
            use loom_runtime::display::physics_plans::{Budget, BudgetInput};
            let limits = match *rest {
                [] => None,
                [bodies, joints, particles, containers, seconds, fps, milliseconds, slow_frames, steps, hz, moving, fixed, game_fps, game_hz, game_steps, cpu, over_seconds, idle, sprites, pixels, frames, Input::Bool(games)] => Some(Budget {
                    bodies: integer(bodies)?,
                    joints: integer(joints)?,
                    particles: integer(particles)?,
                    containers: integer(containers)?,
                    seconds: number(seconds)?,
                    fps: number(fps)?,
                    milliseconds: number(milliseconds)?,
                    slow_frames: integer(slow_frames)?,
                    steps: integer(steps)?,
                    hz: number(hz)?,
                    moving: integer(moving)?,
                    fixed: integer(fixed)?,
                    game_fps: number(game_fps)?,
                    game_hz: number(game_hz)?,
                    game_steps: integer(game_steps)?,
                    cpu: number(cpu)?,
                    over_seconds: integer(over_seconds)?,
                    idle: number(idle)?,
                    sprites: integer(sprites)?,
                    pixels: integer(pixels)?,
                    frames: integer(frames)?,
                    games,
                }),
                _ => return None,
            };
            page.set_physics_budget(limits, BudgetInput { actions: actions as u64, focused, visible });
        }
        [Input::Text("scrollEnqueue"), Input::Text(name), kind, Input::Text(anchor), value, Input::Bool(animated), duration, Input::Bool(queues)] => {
            let kind: u8 = integer(kind)?;
            let (amount, previous) = if matches!(kind, 5 | 6) {
                let height = (!anchor.is_empty()).then(|| {
                    let instance = page.named_instance(anchor)?;
                    page.snapshot().ok()?.layout.reveal_location(instance, u32::MAX).map(|(frame, _)| frame.height)
                }).flatten();
                match height {
                    Some(height) => (height, None),
                    None => (0., (!anchor.is_empty()).then_some(anchor)),
                }
            } else { (number(value)?, None) };
            let request = crate::scroll::request(name, kind, anchor, amount, animated, number(duration)?)?;
            if queues {
                page.request_scroll_after(request, previous);
            } else {
                let preview = page.scroll_moved_by(&request)?;
                w.floats(&[preview.edge])?;
                w.u32(preview.instance)?;
                if let Some(to) = preview.destination {
                    w.u64(page.snapshot().ok()?.session.instances().get(preview.instance as usize)?.identity.0)?;
                    w.floats(&[to.offset])?;
                    w.byte(to.sticks_to_bottom.into())?;
                }
            }
        }
        [Input::Text("segmentTurn"), x, y, scroll, distance, Input::Int(phase), Input::Int(momentum), dx, dy, Input::Bool(shift), Input::Bool(continuing)] => {
            use loom_runtime::controls::{Point, segments_wheel::WheelEvent, swipe_wheel::EventPhase};
            let event = WheelEvent {
                token: 1,
                phase: EventPhase(phase as u64),
                momentum: EventPhase(momentum as u64),
                delta: Point { x: number(dx)?, y: number(dy)? },
                shift,
            };
            let step = page.route_segment_wheel(Point { x: number(x)?, y: number(y)? }, slide(scroll, distance)?, event, continuing).ok()?;
            let bits = u8::from(step.consumed)
                | (u8::from(step.changed) << 1)
                | (u8::from(step.hold) << 2)
                | (u8::from(step.release) << 3)
                | (u8::from(step.first) << 4);
            w.byte(bits)?;
        }
        [Input::Text("stripTurn"), x, y, scroll, distance, Input::Int(phase), Input::Int(momentum), dx, dy, Input::Bool(precise), Input::Bool(replayed)] => {
            use loom_runtime::controls::{segments_wheel::WheelEvent, swipe_wheel::EventPhase};
            let event = WheelEvent {
                token: 1,
                phase: EventPhase(phase as u64),
                momentum: EventPhase(momentum as u64),
                delta: Point { x: number(dx)?, y: number(dy)? },
                shift: false,
            };
            let turn = page.route_strip_wheel(Point { x: number(x)?, y: number(y)? }, slide(scroll, distance)?, event, precise, replayed).ok()?;
            w.byte(u8::from(turn.hold) | (u8::from(turn.clear) << 1) | (u8::from(turn.release) << 2) | (u8::from(turn.reset) << 3))?;
            if let Some(target) = turn.target { w.u32(target)?; }
        }
        [Input::Text("stripStretch"), Input::Bool(continuing), offset, scale, now, delta, timestamp, Input::Int(phase)] => {
            let event = loom_runtime::controls::stretch::Tick {
                phase: loom_runtime::controls::swipe_wheel::EventPhase(phase as u64),
                delta: number(delta)?,
                timestamp: number(timestamp)?,
                now: number(now)?,
            };
            if let Some((offset, settling)) = page.stretch_strip(event, number(offset)?, number(scale)?, continuing) {
                w.floats(&[offset])?;
                w.byte(settling.into())?;
            }
        }
        [Input::Text("stripRelease"), offset, scale, now] => {
            w.byte(page.release_strip(number(offset)?, number(scale)?, number(now)?)?.into())?;
        }
        [Input::Text("stripSettle"), offset, now] => {
            let (offset, settling) = page.settle_strip(number(offset)?, number(now)?)?;
            w.floats(&[offset])?;
            w.byte(settling.into())?;
        }
        [Input::Text("scrollInstance"), name] => {
            let at = page.scroll_instance(match name {
                Input::Null => None,
                Input::Text(name) => Some(name),
                _ => return None,
            })?;
            w.u32(at)?;
        }
        [Input::Text("scrollFrame"), scroll, slid, distance] => {
            let f = page.scroll_frame(integer(scroll)?, slide(slid, distance)?).ok()??;
            if !f.x.is_finite() { return None }
            w.floats(&[f.x, f.y, f.width, f.height])?;
        }
        [Input::Text("scrollView"), name] => {
            let at = match name {
                Input::Null => page.scroll_instance(None)?,
                Input::Text(name) => page.named_instance(name)?,
                _ => return None,
            };
            let snapshot = page.snapshot().ok()?;
            let e = snapshot.layout.element(at as usize)?;
            let tree = &snapshot.layout.layout.tree;
            if !matches!(tree.n(e).kind, loom_runtime::layout::tree::Kind::Scroll | loom_runtime::layout::tree::Kind::HScroll) { return None }
            let (offset, content, size) = (tree.offset(e), tree.content(e), tree.n(e).frame);
            let [top, bottom, lead] = tree.scroll(e).map_or([0.; 3], |s| [s.inset_top, s.inset_bottom, s.lead]);
            let id = snapshot.session.instances().get(at as usize)?.identity;
            w.u64(id.0)?;
            w.floats(&[offset.x, offset.y, content.width, content.height, size.width, size.height, top, bottom, lead])?;
            let goal = snapshot.layout.scroll_goal(e);
            if let Some(goal) = goal.or_else(|| Some(page.scroll_landing(id)?.0)) { w.floats(&[goal])?; }
        }
        [Input::Text("heldRow"), target, slide] => {
            let at = match target {
                Input::Int(-1) => page.scroll_instance(None)? as usize,
                Input::Int(instance) => usize::try_from(instance).ok()?,
                Input::Text(name) => page.scroll_instance(Some(name))? as usize,
                _ => return None,
            };
            let snapshot = page.snapshot().ok()?;
            if loom_runtime::controls::field_capture::protected_ancestor(snapshot.session, at) { return None; }
            let scroll = snapshot.layout.element(at)?;
            let (id, index, y) = snapshot.layout.held_row_in_view(scroll, number(slide)?)?;
            let index = u32::try_from(index).ok()?;
            w.floats(&[y])?;
            let end = index.checked_add(1)?;
            page.with_session(|session| session.with_row_keys(id, index..end, |values, keys| {
                w.value(values, *keys.first()?, 0)
            })).ok()??;
        }
        [Input::Text("inspect"), Input::Int(skip), Input::Int(limit), Input::Bool(details), ref rest @ ..] => {
            let root = match rest {
                [] => None,
                [Input::Text(name)] => Some(page.named_instance(name)?),
                _ => return None,
            };
            inspect(page, root, usize::try_from(skip).ok()?, usize::try_from(limit).ok()?.min(256), details, &mut w)?;
        }
        [Input::Text("mountedRowCount")] => {
            let snapshot = page.snapshot().ok()?;
            let layout = snapshot.layout;
            let tree = &layout.layout.tree;
            let count = snapshot.session.instances().iter().enumerate().filter(|(index, item)| {
                item.row_key.is_some() && layout.element(*index).is_some_and(|e| tree.is_live(e) && !layout.is_hidden(e))
            }).count();
            w.count(count)?;
        }
        [Input::Text("renderedRows"), ref args @ ..] => {
            let (scope, slide, filter) = match args {
                [] => (None, None, &[][..]),
                [scope, scroll, distance, rest @ ..] => {
                    let snapshot = page.snapshot().ok()?;
                    let root = row_scope(&snapshot, id, *scope, reason)?;
                    if awaits_frame(live.presented, snapshot.revision, *scroll) { *reason = Reason::Pending; return None }
                    (root, slide(*scroll, *distance)?, rest)
                }
                _ => return None,
            };
            let (hit, clip) = match filter {
                [] => (None, None),
                [x, y] => {
                    let point = Point { x: number(*x)?, y: number(*y)? };
                    let Some(hit) = page.hit_row(point, slide, scope).ok()? else { return Some(Vec::new()) };
                    (Some((hit, point)), None)
                }
                [x, y, width, height, top] => (None, Some((Frame { x: number(*x)?, y: number(*y)?, width: number(*width)?, height: number(*height)? }, number(*top)?))),
                _ => return None,
            };
            let snapshot = page.snapshot().ok()?;
            let root = match scope { Some(at) => Some(snapshot.layout.element(at as usize)?), None => None };
            let session = snapshot.session;
            let items = session.instances();
            let tree = &snapshot.layout.layout.tree;
            let mut rows = Vec::new();
            let mut pending = Vec::new();
            let range = hit.map_or(0..items.len(), |(row, _)| row as usize..row as usize + 1);
            for at in range {
                let item = items.get(at)?;
                let (Some(key), Some(index), Some(parent)) = (item.row_key, item.row_index, item.parent) else { continue };
                let list = snapshot.layout.element(parent as usize)?;
                if root.is_some_and(|root| root != list && !snapshot.layout.is_inside(list, root)) { continue }
                if !tree.is_lazy(list) || !tree.is_live(list) { continue; }
                pending.clear();
                pending.push(snapshot.layout.element(at)?);
                while let Some(content) = pending.pop() {
                    if !tree.is_live(content) { continue; }
                    if tree.n(content).kind.transparent() {
                        pending.extend(tree.children(content).iter().rev().copied());
                    } else {
                        rows.push((snapshot.layout.instance(content)?, items.get(parent as usize)?.node.0, index, key));
                        break;
                    }
                }
            }
            for (at, node, index, key) in rows {
                if let Some((area, top)) = clip {
                    let Some(visible) = page.visible_frame(at, slide, Some(top)).ok()? else { continue };
                    if loom_runtime::controls::popover::clipped_anchor(visible, area).is_none() { continue }
                }
                if let Some((_, p)) = hit {
                    let Some(r) = page.visible_frame(at, slide, None).ok()? else { continue };
                    if p.x < r.x || p.y < r.y || p.x >= r.x + r.width || p.y >= r.y + r.height { continue }
                }
                let Some(f) = page.scroll_frame(at, slide).ok()? else { continue };
                w.u32(node)?;
                w.u32(index)?;
                w.value(page.snapshot().ok()?.session.values(), key, 0)?;
                w.floats(&[f.x, f.y, f.width, f.height])?;
            }
        }
        [Input::Text("slidePosition"), Input::Int(instance)] => {
            let (position, from, to, curve) = page.slide_motion(u32::try_from(instance).ok()?)?;
            w.floats(&[position])?;
            if let loom_motion::CurveKind::Spring { mass, stiffness, damping, .. } = curve.kind {
                w.floats(&[from, to, curve.duration, mass, stiffness, damping])?;
            }
        }
        [Input::Text("pinRows"), Input::Int(instance), Input::Text("mounted")] => {
            let snapshot = page.snapshot().ok()?;
            let scroll = snapshot.layout.element(usize::try_from(instance).ok()?)?;
            let (list, origin, rows) = snapshot.layout.pin_rows(scroll)?;
            let (_, window) = snapshot.session.lazy_rows(list)?;
            let retained = snapshot.session.retained_rows(list)?;
            w.count(window.len() + retained.len())?;
            for index in window.chain(retained.iter().copied()) { w.u32(index)?; }
            w.floats(&[origin])?;
            w.count(rows.offsets.len())?;
            let end = rows.offsets.len().try_into().ok()?;
            let estimate = rows.resolved_estimate();
            for (&offset, &height) in rows.offsets.iter().zip(&rows.heights) {
                w.floats(&[offset, loom_runtime::layout::rows::known(height, estimate)])?;
            }
            page.with_session(|session| session.with_row_keys(list, 0..end, |values, keys| {
                keys.iter().try_for_each(|&key| w.value(values, key, 0))
            })).ok()??;
        }
        [Input::Text("paintRows"), node] => {
            let snapshot = page.snapshot().ok()?;
            let list = snapshot.layout.element(list_at(snapshot.session, integer(node)?)?)?;
            let range = snapshot.layout.paint_rows(list, snapshot.viewport)?;
            w.u32(range.start)?;
            w.u32(range.end)?;
        }
        [Input::Text("rows"), Input::Int(instance), slide] => {
            let snapshot = page.snapshot().ok()?;
            let scroll = snapshot.layout.element(usize::try_from(instance).ok()?)?;
            let (node, range) = snapshot.layout.visible_rows(scroll, number(slide)?)?;
            w.u32(node)?;
            w.count(range.start)?;
            w.count(range.end)?;
        }
        [Input::Text("contains"), Input::Text(name), Input::Bool(pending)] => {
            w.byte(page.snapshot().ok()?.session.may_have_element(name, pending).ok()?.into())?;
        }
        [Input::Text("built"), Input::Text(name)] => {
            w.byte(page.snapshot().ok()?.session.has_built_element(name).ok()?.into())?;
        }
        [Input::Text("boundLists"), slot, field] => {
            let session = page.snapshot().ok()?.session;
            let field = match field { Input::Null => None, Input::Text(name) => Some(name), _ => return None };
            for at in session.bound_lists(loom_runtime::model::SlotId(integer(slot)?), field).ok()? {
                w.u64(session.instances().get(at as usize)?.identity.0)?;
            }
        }
        [Input::Text(mode @ ("listFacts" | "stickyRows")), Input::Int(id)] => {
            let id = loom_runtime::identity::InstanceId(id as u64);
            let facts = page.host_row_facts(id).ok()?;
            if mode == "stickyRows" {
                w.byte(facts.fixed.into())?;
                w.count(facts.sticky.len())?;
                for &row in &facts.sticky { w.count(row)?; }
            } else {
                w.count(facts.heights.len())?;
                w.floats(&facts.heights)?;
                w.count(facts.sections.len())?;
                for &row in &facts.sections { w.count(row)?; }
            }
        }
        [Input::Text("listKeys"), Input::Int(id)] => {
            let id = loom_runtime::identity::InstanceId(id as u64);
            let count = page.snapshot().ok()?.session.lazy_rows(id)?.0;
            w.u32(count)?;
            page.with_session(|s| s.with_row_keys(id, 0..count, |values, keys| {
                keys.iter().try_for_each(|&key| w.value(values, key, 0))
            })).ok()??;
        }
        [Input::Text("listIndex"), Input::Int(id), key, hint] => {
            let id = loom_runtime::identity::InstanceId(id as u64);
            let hint = super::optional_integer(hint)?;
            w.u32(page.with_session(|s| s.lazy_index_in(id, key, hint)).ok()??)?;
        }
        [Input::Text("listRow"), Input::Int(id), Input::Text(name)] => {
            let id = loom_runtime::identity::InstanceId(id as u64);
            let (index, evaluations) = page.with_session(|s| {
                s.row_with_id(id, name).map(|row| (row, s.evaluations()))
            }).ok()?;
            w.u64(evaluations)?;
            if let Some(index) = index { w.u32(index)?; }
        }
        [Input::Text("rowIndex"), scope @ Input::List(_), key, hint] => {
            let snapshot = page.snapshot().ok()?;
            let root = row_scope(&snapshot, id, scope, reason)??;
            let list = snapshot.session.instances().get(root as usize)?.identity;
            let hint = super::optional_integer(hint)?;
            *reason = Reason::Absent;
            w.u32(page.with_session(|s| s.lazy_index_in(list, key, hint)).ok()??)?;
        }
        [Input::Text("keyboardRow"), scope, Input::Text(name), inset, direction, previous] => {
            let snapshot = page.snapshot().ok()?;
            if Some(snapshot.revision) != live.presented { *reason = Reason::Pending; return None }
            let scroll = row_scope(&snapshot, id, scope, reason)??;
            let scroll = match scope {
                Input::Text(_) => snapshot.layout.laid_instance(snapshot.session, scroll)?,
                _ => scroll,
            };
            let row = keyboard_row(&snapshot, scroll, name, reason)?;
            let previous = match previous {
                Input::Null => None,
                Input::Text(id) => keyboard_row(&snapshot, scroll, id, &mut Reason::Absent),
                _ => return None,
            };
            if let Some(y) = snapshot.layout.keyboard_offset(scroll, row, number(inset)?, super::optional_integer(direction)?, previous) {
                w.floats(&[y])?;
            }
        }
        [Input::Text("motionRow"), scope, key, Input::Text(name), scroll, distance, ref detail @ ..] => {
            let snapshot = page.snapshot().ok()?;
            let root = row_scope(&snapshot, id, scope, reason)?;
            if awaits_frame(live.presented, snapshot.revision, scroll) { *reason = Reason::Pending; return None }
            let at = row_part(&snapshot, root, key, name, reason)?;
            let slide = slide(scroll, distance)?;
            if let [request] = detail {
                row_details(page, at, slide, *request, &mut w, reason)?;
                return Some(w.0)
            }
            if !detail.is_empty() { return None }
            w.u64(snapshot.session.instances().get(at as usize)?.identity.0)?;
            let full = page.scroll_frame(at, slide).ok()??;
            let visible = page.visible_frame(at, slide, None).ok()??;
            w.floats(&[full.x, full.y, full.width, full.height, visible.x, visible.y, visible.width, visible.height])?;
        }
        [Input::Text("headerInputs"), node] => {
            let node = integer(node)?;
            let plan = page.with_session(|s| s.header_inputs(node)).ok()?;
            w.byte(plan.headed.into())?;
            w.count(plan.sticky.len())?;
            for id in plan.sticky { w.u32(id)?; }
            for expr in plan.expressions { w.u32(expr)?; }
            w.u32(u32::MAX)?;
            w.byte(plan.reads_index.into())?;
            w.byte(plan.reach)?;
            if let Some(index) = plan.single { w.u32(index)?; }
        }
        [Input::Text("rowHeaders"), node, start, count, displayed, Input::List(locals), Input::Bool(profile)] => {
            let (node, start, count) = (integer(node)?, integer(start)?, integer(count)?);
            #[cfg(feature = "language-server")]
            let probe = profile.then(loom_runtime::probe::Probe::start);
            let (reads, headers) = page.with_session(|s| s.projected_headers(
                node, start, count, displayed, locals, profile
            )).ok()?;
            w.u32(reads)?;
            w.count(headers.len())?;
            for (index, kind) in headers { w.u32(index)?; w.byte(kind)?; }
            #[cfg(feature = "language-server")]
            if let Some(probe) = probe { w.profile(probe)?; }
        }
        [Input::Text("rowReadsIndex"), node, Input::Bool(actions)] => {
            let node = integer(node)?;
            w.byte(page.with_session(|s| s.row_reads_index(node, actions)).ok()?.into())?;
        }
        [Input::Text("rowIndex"), node, key, hint] => {
            let node = integer(node)?;
            let hint = super::optional_integer(hint)?;
            w.u32(page.with_session(|s| s.lazy_index(node, key, hint)).ok()??)?;
        }
        [Input::Text("restPager"), instance] => {
            page.rest_pager(integer(instance)?)?;
            w.byte(1)?;
        }
        [Input::Text("keepPage"), instance, index] => {
            page.keep_page(integer(instance)?, integer(index)?)?;
            w.byte(1)?;
        }
        [Input::Text(mode @ ("pagerLayout" | "pagerState")), instance] => {
            use loom_runtime::layout::tree::bit;
            let instance = integer::<u32>(instance)?;
            let snapshot = page.snapshot().ok()?;
            let layout = &snapshot.layout.layout;
            let tree = &layout.tree;
            let e = snapshot.layout.element(instance as usize)?;
            if !tree.is_pager(e) || !tree.n(e).has(bit::LAID) { return None; }
            let pages = tree.n(e).laid;
            let state = tree.scroll(e)?;
            if mode == "pagerLayout" {
                w.count(layout.measure_count)?;
                w.byte(direction(tree.n(e)))?;
            }
            w.count(pages.len())?;
            w.count((state.pager_shown + 1) as usize)?;
            w.count((state.pager_keep + 1) as usize)?;
            if mode == "pagerState" {
                if let Some((x, ..)) = page.slide_motion(instance) {
                    w.floats(&[x])?;
                }
                return Some(w.0);
            }
            let frame = tree.n(e).frame;
            w.floats(&[frame.x, frame.y, frame.width, frame.height])?;
            for i in 0..pages.len() {
                let child = tree.id(pages, i);
                let node = tree.n(child);
                let attached = i as i32 == state.pager_shown || i as i32 == state.pager_keep;
                let pending = !node.has(bit::MEASURED) || node.has(bit::PENDING | bit::DEFERRED | bit::HELD)
                    || tree.held.iter().any(|&held| snapshot.layout.is_inside(held, child));
                w.byte(direction(node) | (u8::from(attached) << 2) | (u8::from(pending) << 3))?;
                let f = node.frame;
                w.floats(&[f.x, f.y, f.width, f.height])?;
            }
        }
        [Input::Text(mode @ ("openingFrames" | "hostFrames" | "placedFrames"))]
        | [Input::Text(mode @ ("hostFrames" | "placedFrames")), Input::Text("revision")] => {
            use loom_runtime::layout::tree::bit;
            let snapshot = page.snapshot().ok()?;
            if request.len() == 2 {
                w.u64(snapshot.session.evaluations())?;
                w.u64(snapshot.session.row_updates())?;
                w.u64(snapshot.session.revision())?;
            }
            let tree = &snapshot.layout.layout.tree;
            let placement = mode == "placedFrames";
            let host = placement || mode == "hostFrames";
            let mut rows = std::collections::HashMap::<u32, Vec<u32>>::new();
            let instances = snapshot.session.instances();
            if host {
                for item in instances {
                    if let (Some(parent), Some(index)) = (item.parent, item.row_index) {
                        rows.entry(parent).or_default().push(index);
                    }
                }
            }
            let (mut lazy, mut told) = (None, vec![]);
            let mut placed = Vec::new();
            for (at, item) in instances.iter().enumerate() {
                if let Some(list) = lazy {
                    if item.parent.is_some_and(|parent| parent >= list) {
                        use loom_runtime::layout::tree::Kind;
                        let kind = Kind::from_code(item.kind)?;
                        if kind.is_input() || matches!(kind, Kind::Scene3D | Kind::Media) {
                            return None;
                        }
                        continue;
                    }
                    lazy = None;
                }
                let element = snapshot.layout.element(at)?;
                if !tree.is_live(element) {
                    return None;
                }
                let node = tree.n(element);
                let list = tree.is_lazy(element);
                let movable = !list
                    && item.kind == Kind::ForEach as u8
                    && item
                        .properties
                        .slice(snapshot.session.properties())
                        .is_some_and(|properties| properties.iter().any(|property| property.key == 114));
                let host_list = host && (list || movable);
                if list && !host { lazy = Some(at as u32); }
                let scroll = tree.scroll(element).filter(|_| host && matches!(node.kind, Kind::Scroll | Kind::HScroll | Kind::TokenField));
                w.u32(item.node.0)?;
                w.byte(item.kind)?;
                let deferred_page = node.has(bit::DEFERRED) && tree.host(element).is_some_and(|parent| tree.is_pager(parent));
                let measured = placement && node.has(bit::MEASURED) && !deferred_page;
                let pager = placement && tree.is_pager(element);
                let table = (host && list).then(|| tree.rows(element)).filter(|r| {
                    let count = r.elements.len();
                    r.offsets.len() == count && r.heights.len() == count && (placement
                        || live.scrolls.rows.get(&item.identity).is_some_and(|told| told.0 != r.total || told.1 != r.offsets)
                            && snapshot.session.lazy_rows(item.identity).is_some_and(|rows| rows.0 as usize == count))
                });
                w.byte(u8::from(node.has(bit::RTL)) | u8::from(node.has(bit::MIRRORED)) << 1
                    | u8::from(scroll.is_some()) << 2 | u8::from(host_list) << 3
                    | u8::from(measured) << 4 | u8::from(pager) << 5 | u8::from(table.is_some()) << 6
                    | u8::from(scroll.is_some() && tree.sticks_to_bottom(element)) << 7)?;
                w.u32(u32::from(node.choice))?;
                let f = if placement && tree.style(element).has(loom_runtime::layout::style::flag::HIDDEN)
                    && tree.host(element).is_none_or(|parent| tree.n(parent).kind != Kind::Fits)
                {
                    Frame::default()
                } else {
                    node.frame
                };
                w.floats(&[f.x, f.y, f.width, f.height])?;
                if let Some(s) = scroll {
                    told.push((item.identity, [s.offset.x, s.offset.y]));
                    w.floats(&[s.content.width, s.content.height, s.offset.x, s.offset.y, s.lead])?;
                    if placement {
                        w.u64(item.identity.0)?;
                        if let Some(anchor) = live.scrolls.anchors.get(&item.identity) {
                            let row = if pager { None } else { anchor.row };
                            placed.push(PlacedAnchor { scroll: element, shift: s.anchor_shift, row, matched: false, basis: None });
                        }
                    }
                }
                if pager {
                    let s = scroll?;
                    w.u32(s.pager_shown as u32)?;
                    w.u32(s.pager_keep as u32)?;
                    w.floats(&[s.pager_offset, s.reveal_from])?;
                }
                if placement && list {
                    for anchor in &mut placed { anchor.list(tree, element, item.node.0, table); }
                }
                if let Some(r) = table {
                    w.count(r.cells.map_or(0, |g| g.columns))?;
                    if let Some(g) = r.cells {
                        w.floats(&[g.width, g.spacing, g.row_spacing, g.total, g.height])?;
                    }
                    w.floats(&[r.total])?;
                    w.count(r.heights.len())?;
                    w.floats(&r.offsets)?;
                    w.floats(&r.heights)?;
                    w.count(r.headers.len())?;
                    for &header in &r.headers { w.count(header)?; }
                    let told = live.scrolls.rows.entry(item.identity).or_default();
                    told.0 = r.total;
                    told.1.clone_from(&r.offsets);
                }
                if host_list {
                    let (visible, pin) = if list {
                        snapshot.layout.row_window(element, snapshot.viewport)
                    } else {
                        let count = rows.get(&(at as u32)).map_or(0, Vec::len).try_into().ok()?;
                        (0..count, None)
                    };
                    let (index, dy) = pin.unwrap_or((u32::MAX, 0.));
                    if placement {
                        w.u64(item.identity.0)?;
                        w.byte(snapshot.layout.has_headers(element).into())?;
                        let nodes = snapshot.layout.header_nodes(element);
                        w.count(nodes.len())?;
                        for &node in nodes { w.u32(node)?; }
                    }
                    w.u32(visible.start)?;
                    w.u32(visible.end)?;
                    w.u32(index)?;
                    w.floats(&[dy])?;
                    let realized = rows.get(&(at as u32)).map_or(&[][..], Vec::as_slice);
                    w.count(realized.len())?;
                    for index in realized { w.u32(*index)?; }
                }
            }
            for report in placed {
                if let Some(anchor) = live.scrolls.anchors.get_mut(&snapshot.layout.identity(report.scroll)) {
                    let moved_index = report.basis.map_or(0., |basis| basis - anchor.origin);
                    anchor.placed = Some(report.shift - moved_index);
                }
            }
            live.scrolls.rows.retain(|&id, _| snapshot.session.lazy_rows(id).is_some());
            if host { page.tell_offsets(told); }
        }
        [Input::Text("frame"), way @ Input::List(_)] => {
            let id = row_ways::rows(page, &[way])?.pop()??;
            let at = page.snapshot().ok()?.layout.mounted_instance(id)?;
            let f = page.unposed_frame(at).ok()?;
            w.floats(&[f.x, f.y, f.width, f.height])?;
        }
        [Input::Text(op @ ("frame" | "drawnFrame")), Input::Text(name)] if !name.is_empty() => {
            *reason = Reason::Unavailable;
            let snapshot = page.snapshot().ok()?;
            let at = snapshot.layout.laid_instance(snapshot.session, unique(&snapshot, name, None, reason)?)?;
            let f = if op == "frame" {
                page.control_frame(at).ok()?
            } else {
                let frame = page.scroll_frame(at, None).ok()?;
                *reason = Reason::Absent;
                frame?
            };
            w.floats(&[f.x, f.y, f.width, f.height])?;
        }
        [Input::Text("rect"), Input::Int(key), ref tail @ ..] => {
            let at = match tail {
                [] => instance(page, key)?,
                [Input::Int(ordinal)] => resolve(page, key, *ordinal)?,
                _ => return None,
            };
            let f = page.inspected_frame(at).ok()?;
            w.floats(&[f.x, f.y, f.width, f.height])?;
        }
        [Input::Text("rect"), Input::Text(name), Input::Bool(skip_hidden), ref placement @ ..] => {
            let slide = match placement {
                [] => None,
                [scroll, distance] => Some(slide(*scroll, *distance)?),
                _ => return None,
            };
            let stays = matches!(slide, Some(None));
            let known = live.shown_rects.iter().position(|shown| stays && shown.name == name && shown.skips_hidden == skip_hidden);
            let undrawn = slide.is_some() && Some(page.revision().ok()?) != live.presented;
            if undrawn {
                *reason = Reason::Pending;
                live.presented?;
                if let Some(known) = known {
                    let f = live.shown_rects.get(known)?.frame;
                    w.floats(&[f.x, f.y, f.width, f.height])?;
                    return Some(w.0);
                }
                if !stays { return None; }
            }
            if let Some(known) = known { live.shown_rects.remove(known); }
            let at = if slide.is_none() { page.named_instance(name)? } else { unique(&page.snapshot().ok()?, name, None, reason)? };
            let snapshot = page.snapshot().ok()?;
            let laid = snapshot.layout.laid_instance(snapshot.session, at)?;
            if skip_hidden && is_hidden(page, laid)? { return None; }
            let f = match slide {
                None => page.inspected_frame(laid).ok()?,
                Some(slide) => page.scroll_frame(laid, slide).ok()??,
            };
            if stays && !undrawn {
                let id = page.snapshot().ok()?.session.instances().get(at as usize)?.identity;
                if live.shown_rects.len() == SHOWN_RECTS { live.shown_rects.remove(0); }
                live.shown_rects.push(ShownRect { name: name.to_owned(), skips_hidden: skip_hidden, id, frame: f });
            }
            w.floats(&[f.x, f.y, f.width, f.height])?;
        }
        [Input::Text("style"), Input::Text(name)] => {
            let at = page.named_instance(name)?;
            let snapshot = page.snapshot().ok()?;
            host::append_target(snapshot.session, at, &mut w.0)?;
        }
        [Input::Text("keyframes"), Input::Text(name)] => {
            let at = page.named_instance(name)?;
            let session = page.snapshot().ok()?.session;
            let item = session.instances().get(at as usize)?;
            let props = item.properties.slice(session.properties())?;
            let frames = props.iter().rev().find(|p| p.key == host::KEYFRAMES_KEY)?;
            w.value(session.values(), frames.value, 0)?;
        }
        [Input::Text(mode @ ("elements" | "hostElements")), since, ref tail @ ..] => {
            let retry: &[Input<'_>] = match tail {
                [] => &[][..],
                [Input::List(indices)] if mode == "hostElements" => *indices,
                _ => return None,
            };
            let snapshot = page.snapshot().ok()?;
            let session = snapshot.session;
            let prior = match since {
                Input::Int(n) => Some(n as u64),
                Input::Null => None,
                _ => return None,
            };
            w.u64(session.evaluations())?;
            w.u64(session.row_updates())?;
            let unchanged = prior.filter(|&since| session.elements_unchanged_since(since));
            w.u64(unchanged.unwrap_or_else(|| session.revision()))?;
            if unchanged.is_some() {
                for input in retry {
                    let &Input::Int(index) = input else { return None };
                    let at = u32::try_from(index).ok()?;
                    if session.instances().get(at as usize).is_some_and(|item| item.kind == Kind::ForEach as u8)
                        && let Some(ranges) = loom_runtime::access::row_ranges(session, snapshot.layout, at).ok()? {
                        w.u32(at)?;
                        write_row_ranges(&mut w, &ranges)?;
                    }
                }
                return Some(w.0);
            }
            let immediate = prior.is_some_and(|since| session.elements_follow(since));
            let previous = session.previous_elements(prior);
            let delta = session.host_changes(prior);
            w.byte(match delta { None => 1, Some((_, true)) => 2, _ => 0 })?;
            let changes = delta.map(|(indices, _)| indices);
            let mut changed = vec![changes.is_none(); session.instances().len()];
            for &index in changes.unwrap_or_default() { *changed.get_mut(index as usize)? = true; }
            if let Some(indices) = changes {
                let mut inherited = vec![false; changed.len()];
                for &index in indices {
                    let item = &session.instances()[index as usize];
                    inherited[index as usize] = item.properties.slice(session.properties())?.iter().any(|p| host::is_inherited(p.key));
                }
                if inherited.contains(&true) {
                    for (at, item) in session.instances().iter().enumerate() {
                        if item.parent.is_some_and(|parent| inherited[parent as usize]) {
                            inherited[at] = true;
                            changed[at] = true;
                        }
                    }
                }
            }
            let mut kept = Vec::new();
            if changes.is_some() {
                kept.extend(session.instances().iter().zip(&changed).map(|(item, &dirty)| !dirty && item.locals.count == 0));
            } else if immediate && let Some(window) = session.rearranged().filter(|e| !e.from_list_ops && e.dirty.is_empty() && !e.reused_in_fresh) {
                kept = window.order.iter().cloned().flatten().map(|at| at < window.before).collect();
                if kept.len() != changed.len() { return None; }
                for ((keep, item), flag) in kept.iter().zip(session.instances()).zip(&mut changed) {
                    if *keep { *flag = item.kind == 16 && window.lists.contains(&item.identity); }
                }
            }
            let projected = live.projection.as_deref().filter(|p| prior == Some(p.revision));
            let projection = Projection::capture(session, projected, previous.as_deref(), &mut kept);
            let hosting = mode == "hostElements";
            let mut pointer_census = 0;
            w.count(changed.len())?;
            for (at, (item, changed)) in session.instances().iter().zip(changed).enumerate() {
                if hosting { super::style::include_pointers(session, item, &mut pointer_census)?; }
                w.u64(item.identity.0)?;
                let origin = previous.as_ref().map(|ids| ids[at]).filter(|&id| id != item.identity);
                let rows = (item.kind == 16).then(|| session.lazy_rows(item.identity)).flatten();
                w.u32(rows.map_or(u32::MAX, |(count, _)| count))?;
                let inserted = item.row_index.zip(item.parent).is_some_and(|(row, at)| {
                    snapshot.layout.gained_row(session.instances()[at as usize].identity, row)
                });
                let moves = if item.kind == Kind::ForEach as u8 {
                    loom_runtime::access::row_ranges(session, snapshot.layout, at as u32).ok()?
                } else { None };
                w.byte(u8::from(item.row_key.is_some()) | (u8::from(changed) << 1) | (u8::from(inserted) << 3) | (u8::from(origin.is_some()) << 4) | (u8::from(moves.is_some()) << 5))?;
                if let Some(id) = origin { w.u64(id.0)?; }
                if let Some(key) = item.row_key { w.value(session.values(), key, 0)?; }
                if let Some(runs) = moves { write_row_ranges(&mut w, &runs)?; }
            }
            if hosting { w.byte(pointer_census)?; }
            let placement = (!hosting).then_some(snapshot.layout);
            write_tree(session, placement, 0, &mut w, &kept, projection.as_deref(), host::append_inspected)?;
            live.projection = projection;
        }
        [Input::Text("placedTree")] => {
            let snapshot = page.snapshot().ok()?;
            write_row_tree(snapshot.session, snapshot.layout, 0, &mut w)?;
        }
        [Input::Text("awaitsRows"), Input::Int(id)] => {
            w.byte(page.snapshot().ok()?.layout.awaits_rows_in(loom_runtime::identity::InstanceId(id as u64)).into())?;
        }
        [Input::Text("finishResize")] => w.byte(page.finish_host_resize().into())?,
        [Input::Text("staleText"), Input::List(ordinals)] => {
            let (refresh, seen, arrived) = live.library.new_letters()?;
            let owns = arrived.since(seen) && live.metrics.hosted.as_ref().is_some_and(super::Hosted::measures_texts);
            if !ordinals.is_empty() || owns {
                let snapshot = page.snapshot().ok()?;
                let mut wanted = ordinals.iter().map(|&v| integer::<usize>(v)).peekable();
                let mut instances = Vec::new();
                let mut text = String::new();
                for (ordinal, (at, _)) in snapshot.session.instances().iter().enumerate()
                    .filter(|(_, item)| Kind::from_code(item.kind) == Some(Kind::Text)).enumerate() {
                    let instance = at as u32;
                    if wanted.peek() == Some(&Some(ordinal)) {
                        wanted.next();
                    } else {
                        if !owns || super::find::is_secret(snapshot.session, instance) { continue; }
                        snapshot.layout.content_into(snapshot.session, instance, &mut text).ok()?;
                        if !arrived.affects(seen, &text) { continue; }
                    }
                    instances.push(instance);
                }
                if wanted.next().is_some() { return None; }
                if !instances.is_empty() {
                    live.metrics.forget_hosted_texts(snapshot.session, &instances);
                    page.invalidate_text_measurements(&instances);
                }
            }
            w.byte(refresh.into())?;
        }
        [Input::Text("motionRow"), Input::Text(name), selector] => {
            let snapshot = page.snapshot().ok()?;
            if awaits_frame(live.presented, snapshot.revision, Input::Null) { *reason = Reason::Pending; return None }
            let at = unique(&snapshot, name, None, reason)?;
            let detail = match selector {
                Input::Int(index) => {
                    let items = snapshot.session.instances();
                    let row = std::iter::successors(Some(at), |&i| items[i as usize].parent).find_map(|i| items[i as usize].row_index)?;
                    if i64::from(row) != index { *reason = Reason::Stale; return None }
                    Input::Text("inspect")
                }
                Input::Null => Input::Text("target"),
                _ => return None,
            };
            row_details(page, at, None, detail, &mut w, reason)?;
        }
        [Input::Text("lentRow"), Input::Text(name), ref scope @ ..] => {
            let at = match scope {
                [] => page.named_instance(name)?,
                [Input::Int(identity)] => page.named_descendant(name, instance(page, *identity)?)?,
                _ => return None,
            };
            let frame = page.inspected_frame(at).ok()?;
            write_lent_target(page, at, frame, Loan::Inspection, &mut w)?;
        }
        [Input::Text("lentRow"), Input::Int(node), Input::Int(name)] => {
            let at = resolve(page, node, name)?;
            let frame = lent_frame(page, at)?;
            write_lent_target(page, at, frame, Loan::Action, &mut w)?;
        }
        [Input::Text(kind @ ("lentRow" | "pointerRow")), target @ (Input::Int(_) | Input::Bool(true))] => {
            let at = match target {
                Input::Int(identity) => instance(page, identity)?,
                _ => page.snapshot().ok()?.layout.mounted_instance(page.activated()?)?,
            };
            let frame = lent_frame(page, at)?;
            let loan = if kind == "pointerRow" { Loan::Pointer } else { Loan::Action };
            write_lent_target(page, at, frame, loan, &mut w)?;
        }
        [Input::Text("horizontalSwipe"), x, y] => {
            let (kind, local_x, width) = page.horizontal_swipe(loom_runtime::controls::Point { x: number(x)?, y: number(y)? }).ok()?;
            w.byte(kind)?;
            if kind == 2 { w.floats(&[local_x, width])?; }
        }
        [Input::Text("pagerBlocksSwipeBack")] => {
            w.byte(u8::from(page.pager_blocks_swipe_back().ok()?))?;
        }
        _ => return None,
    }
    Some(w.0)
}

fn wheel_turns_field(dx: f64, dy: f64) -> bool {
    dy != 0. && dy.abs() >= dx.abs()
}

#[cfg(test)]
mod wheel_tests {
    use super::wheel_turns_field;

    #[test]
    fn field_wheel_requires_a_vertical_dominant_delta() {
        for (dx, dy, expected) in [(0., 1., true), (1., 1., true), (-1., 1., true), (2., 1., false), (0., -1., true), (1., 0., false), (0., 0., false)] {
            assert_eq!(wheel_turns_field(dx, dy), expected, "{dx}, {dy}");
        }
    }
}

fn write_row_ranges(w: &mut Writer, runs: &[loom_runtime::access::RowMoveRange]) -> Option<()> {
    w.count(runs.len())?;
    for run in runs {
        w.count(run.start)?;
        w.count(run.end)?;
        w.count(*run.range.start())?;
        w.count(*run.range.end())?;
    }
    Some(())
}

fn inspect(page: &mut loom_runtime::page::Page<'_>, root: Option<u32>, skip: usize, limit: usize, details: bool, w: &mut Writer) -> Option<()> {
    use loom_runtime::layout::style::flag;
    let mut rows = Vec::new();
    {
        let layout = page.snapshot().ok()?.layout;
        let tree = &layout.layout.tree;
        let mut todo = vec![(layout.element(root.unwrap_or(0) as usize)?, 0u32, String::from("@0"), None)];
        let mut seen = 0;
        while let Some((e, depth, path, selected)) = todo.pop() {
            if !tree.is_live(e) || !details && tree.style(e).has(flag::HIDDEN) { continue; }
            let kind = tree.n(e).kind;
            if !kind.transparent() && selected.is_some_and(|chosen| e != chosen) { continue; }
            if seen >= skip {
                let node = tree.n(e);
                let measured = root.is_some() && node.has(loom_runtime::layout::tree::bit::MEASURED);
                rows.push((layout.instance(e)?, depth, path.clone(), direction(node) | (u8::from(measured) << 2)));
                if rows.len() > limit { break; }
            }
            seen += 1;
            let chosen = if kind == Kind::Fits { Some(tree.chosen(e)) } else { selected.filter(|_| kind.transparent()) };
            let level = depth + u32::from(!kind.transparent());
            for (i, &child) in tree.children(e).iter().enumerate().rev() {
                todo.push((child, level, format!("{path}.{i}"), chosen));
            }
        }
    }
    w.u32(0)?;
    for (index, (at, depth, path, direction)) in rows.into_iter().enumerate() {
        if index == limit || w.0.len() >= 512 << 10 {
            w.0[..4].copy_from_slice(&u32::try_from(skip + index).ok()?.to_le_bytes());
            break;
        }
        let f = page.inspected_frame_in(at, root).unwrap_or_default();
        let session = page.snapshot().ok()?.session;
        let item = session.instances().get(at as usize)?;
        let start = w.0.len();
        w.u32(0)?;
        w.u32(depth)?;
        w.string(&path)?;
        w.put(&item.identity.0.to_le_bytes())?;
        w.u32(item.node.0)?;
        w.byte(direction)?;
        w.floats(&[f.x, f.y, f.width, f.height])?;
        write_target(session, at, w)?;
        close_record(&mut w.0, start)?;
    }
    Some(())
}

fn close_record(out: &mut [u8], start: usize) -> Option<()> {
    let size = u32::try_from(out.len().checked_sub(start + 4)?).ok()?;
    out.get_mut(start..start + 4)?.copy_from_slice(&size.to_le_bytes());
    Some(())
}

pub(super) fn write_hit(page: &mut loom_runtime::page::Page<'_>, hit: loom_runtime::controls::hit::Hit, w: &mut Writer, with_segment: bool) -> Option<()> {
    let frame = page.anchor(hit.instance, None).ok()??;
    write_hit_frame(page, hit, w, with_segment, frame)
}

fn write_hit_frame(page: &loom_runtime::page::Page<'_>, hit: loom_runtime::controls::hit::Hit, w: &mut Writer, with_segment: bool, frame: Frame) -> Option<()> {
    let at = hit.instance;
    let session = page.snapshot().ok()?.session;
    let item = session.instances().get(at as usize)?;
    w.put(&item.identity.0.to_le_bytes())?;
    w.u32(item.node.0)?;
    w.floats(&[hit.point.x, hit.point.y, frame.x, frame.y, frame.width, frame.height])?;
    if with_segment {
        let segment = if item.kind == loom_runtime::layout::tree::Kind::Segments as u8 {
            page.strip_slot(item.identity, hit.point.x).map_or(-1, |i| i as i64)
        } else { -1 };
        w.put(&segment.to_le_bytes())?;
    }
    write_target(session, at, w)
}

pub(super) fn write_row_tree(session: &super::Session<'_>, layout: &loom_runtime::layout::page::PageLayout, at: u32, w: &mut Writer) -> Option<()> {
    write_tree(session, Some(layout), at, w, &[], None, host::append_target)
}

fn write_tree(
    session: &super::Session<'_>,
    layout: Option<&loom_runtime::layout::page::PageLayout>,
    at: u32,
    w: &mut Writer,
    kept: &[bool],
    projection: Option<&Projection>,
    append: impl Fn(&super::Session<'_>, u32, &mut Vec<u8>) -> Option<()>,
) -> Option<()> {
    let mut written = Map::default();
    for (index, item) in session.instances().iter().enumerate().skip(at as usize) {
        if index as u32 != at && item.parent.is_none_or(|parent| parent < at) {
            break;
        }
        if layout.is_some() || index as u32 != at {
            w.u32(item.parent.unwrap_or(at).saturating_sub(at))?;
        }
        if kept.get(index) == Some(&true) {
            w.u32(u32::MAX)?;
            continue;
        }
        if let Some(layout) = layout {
            let tree = &layout.layout.tree;
            let node = layout.element(index).filter(|element| tree.is_live(*element)).map(|element| tree.n(element));
            write_page_frame(item, node, false, w)?;
        } else {
            w.u32(item.node.0)?;
            w.byte(item.kind)?;
        }
        let start = w.0.len();
        w.u32(0)?;
        let mut fields = projection.and_then(|p| p.fields(item.identity));
        let style = fields.as_mut().and_then(|fields| fields.next_back());
        write_locals(session, index as u32, w, Some(&mut written), fields.into_iter().flatten())?;
        if let Some(style) = style { w.put(style)?; }
        else { append(session, index as u32, &mut w.0)?; }
        close_record(&mut w.0, start)?;
    }
    Some(())
}

pub(super) fn write_target(session: &loom_runtime::session::Session<'_>, at: u32, w: &mut Writer) -> Option<()> {
    write_locals(session, at, w, None, std::iter::empty())?;
    host::append_target(session, at, &mut w.0)
}

fn write_locals<'a>(
    session: &super::Session<'_>, at: u32, w: &mut Writer,
    mut written: Option<&mut Map<(bool, u32, u32), usize>>,
    mut fields: impl Iterator<Item = &'a [u8]>,
) -> Option<()> {
    let locals = session.instance_locals(at)?;
    w.count(locals.len())?;
    for &value in locals {
        let bytes = fields.next();
        if let (Some(written), Some(key)) = (&mut written, shared_key(value)) {
            if let Some(&index) = written.get(&key) {
                w.byte(255)?;
                w.count(index)?;
                continue;
            }
            written.insert(key, written.len());
        }
        if let Some(bytes) = bytes { w.put(bytes)?; } else { w.value(session.values(), value, 0)?; }
    }
    Some(())
}

fn direction(node: &loom_runtime::layout::tree::Node) -> u8 {
    use loom_runtime::layout::tree::bit;
    u8::from(node.has(bit::RTL)) | u8::from(node.has(bit::MIRRORED)) << 1
}

fn write_page_frame(
    item: &loom_runtime::session::Instance,
    node: Option<&loom_runtime::layout::tree::Node>,
    disabled: bool,
    w: &mut Writer,
) -> Option<()> {
    w.u32(item.node.0)?;
    w.byte(item.kind)?;
    w.byte(node.map_or(0, direction) | (u8::from(disabled) << 3))?;
    w.u32(node.map_or(0, |n| u32::from(n.choice)))?;
    let f = node.map(|n| n.frame).unwrap_or_default();
    w.floats(&[f.x, f.y, f.width, f.height])
}

enum Loan { Inspection, Action, Pointer }

fn lent_frame(page: &mut loom_runtime::page::Page<'_>, at: u32) -> Option<Frame> {
    page.control_frame(at).or_else(|_| page.inspected_frame(at)).ok()
}

fn write_lent_target(page: &loom_runtime::page::Page<'_>, at: u32, frame: loom_runtime::model::Frame, loan: Loan, w: &mut Writer) -> Option<()> {
    let with_path = matches!(loan, Loan::Inspection);
    let snapshot = page.snapshot().ok()?;
    let session = snapshot.session;
    let items = session.instances();
    let item = items.get(at as usize)?;
    let tree = &snapshot.layout.layout.tree;
    let element = snapshot.layout.element(at as usize)?;
    let own = tree.n(element);
    let strip = with_path && own.kind == loom_runtime::layout::tree::Kind::HScroll;
    w.put(&item.identity.0.to_le_bytes())?;
    w.u32(item.node.0)?;
    w.u32(crate::mac_display::name(items, at as usize))?;
    w.byte(direction(own) | (u8::from(with_path) << 2) | (u8::from(strip) << 3))?;
    w.floats(&[frame.x, frame.y, frame.width, frame.height])?;
    if strip {
        let content = tree.content(element);
        let offset = tree.offset(element);
        w.floats(&[offset.x, offset.y, content.width, content.height])?;
    }
    if with_path {
        let start = w.0.len();
        w.u32(0)?;
        let mut current = Some(at);
        while let Some(index) = current {
            let item = items.get(index as usize)?;
            let element = snapshot.layout.element(index as usize)?;
            const DISABLED_KEY: u16 = 58;
            let props = item.properties.slice(session.properties())?;
            let disabled = props.iter().rev().find(|p| p.key == DISABLED_KEY)
                .is_some_and(|p| session.values().truth(p.value).unwrap_or(true));
            write_page_frame(item, Some(snapshot.layout.layout.tree.n(element)), disabled, w)?;
            current = item.parent;
        }
        close_record(&mut w.0, start)?;
    }
    if matches!(loan, Loan::Pointer) { host::append_target(session, at, &mut w.0) }
    else { write_target(session, at, w) }
}

pub(super) fn instance(page: &loom_runtime::page::Page<'_>, identity: i64) -> Option<u32> {
    page.snapshot().ok()?.session.instances().iter().position(|item| item.identity.0 == identity as u64).map(|at| at as u32)
}

fn lift(page: &mut loom_runtime::page::Page<'_>) -> Option<()> {
    let lifted = super::media_slots::lifted(&page.snapshot().ok()?);
    page.set_lifted(lifted).ok()
}

fn identity(page: &loom_runtime::page::Page<'_>, owner: Input<'_>) -> Option<i64> {
    match owner {
        Input::Int(key) => Some(key),
        Input::List(_) => Some(row_ways::rows(page, &[owner])?.pop()??.0 as i64),
        _ => None,
    }
}

fn found_mark(mark: Input<'_>) -> Option<(Input<'_>, [f64; 4], Vec<Frame>)> {
    let Input::List(&[way, Input::List(color), Input::List(sides)]) = mark else { return None };
    let numbers = |list: &[Input<'_>]| list.iter().map(|&side| number(side).filter(|side| side.is_finite())).collect::<Option<Vec<_>>>();
    let frames = numbers(sides)?.as_chunks().0.iter().map(|&[x, y, width, height]| Frame { x, y, width, height }).collect();
    Some((way, numbers(color)?.try_into().ok()?, frames))
}

fn decode_host_text_batch(
    items: &[Input<'_>],
) -> Option<Vec<(String, i64, loom_runtime::layout::host_text::HostTextEntry)>> {
    use loom_runtime::layout::{
        box_model::Size,
        host_text::{
            HostTextEntry, HostTextFont, HostTextLayout, HostTextPiece, HostTextStep,
            MAX_BATCH, MAX_NAME_BYTES, MAX_STEPS,
        },
    };
    if items.len() > MAX_BATCH {
        return None;
    }
    let rgba = |v: Input<'_>| -> Option<[f64; 4]> {
        let &[r, g, b, a] = super::list(v)? else { return None };
        Some([number(r)?, number(g)?, number(b)?, number(a)?])
    };
    let mut out = Vec::with_capacity(items.len());
    for &item in items {
        let fields = super::list(item)?;
        let name = super::text(*fields.first()?)?;
        let generation: i64 = integer(*fields.get(1)?)?;
        let kind: u8 = integer(*fields.get(2)?)?;
        let bad_name = name.is_empty() || name.len() > MAX_NAME_BYTES;
        let entry = match kind {
            1 if fields.len() == 3 => HostTextEntry::Complex,
            2 if fields.len() == 3 => HostTextEntry::Plain,
            0 if fields.len() == 8 => {
                let width = number(fields[3])?;
                let height = number(fields[4])?;
                let mut baseline = match fields[5] {
                    Input::Null => None,
                    v => Some(number(v)?),
                };
                let mut lines: u32 = integer(fields[6])?;
                let raw_steps = super::list(fields[7])?;
                if bad_name || raw_steps.len() > MAX_STEPS {
                    HostTextEntry::Complex
                } else {
                    let mut steps = Vec::with_capacity(raw_steps.len());
                    for &raw in raw_steps {
                        let step = super::list(raw)?;
                        let tag: u8 = integer(*step.first()?)?;
                        match tag {
                            0 | 2 if step.len() == 9 || (step.len() == 6 && matches!(step[5], Input::Null)) => {
                                let rect = Frame {
                                    x: number(step[1])?,
                                    y: number(step[2])?,
                                    width: number(step[3])?,
                                    height: number(step[4])?,
                                };
                                let color = if step.len() == 9 {
                                    Some([number(step[5])?, number(step[6])?, number(step[7])?, number(step[8])?])
                                } else {
                                    None
                                };
                                steps.push(if tag == 0 { HostTextStep::Fill { rect, color } } else { HostTextStep::Cover { rect, color } });
                            }
                            1 if step.len() == 11 => {
                                let color = match step[8] {
                                    Input::Null => None,
                                    v => Some(rgba(v)?),
                                };
                                steps.push(HostTextStep::Letters(HostTextPiece {
                                    text: super::text(step[1])?.to_owned(),
                                    font: HostTextFont {
                                        family: super::text(step[2])?.to_owned(),
                                        size: number(step[3])?,
                                        weight: number(step[4])?,
                                        features: super::text(step[5])?.to_owned(),
                                    },
                                    kern: number(step[6])?,
                                    flags: integer(step[7])?,
                                    color,
                                    ink_changes: Vec::new(),
                                    x: number(step[9])?,
                                    baseline: number(step[10])?,
                                }));
                            }
                            3 if step.len() == 9 => {
                                let area = Frame { y: number(step[2])?, height: number(step[3])?, ..Frame::default() };
                                let scale = number(step[4])?;
                                if !area.y.is_finite() || !area.height.is_finite() || !scale.is_finite() || scale <= 0. {
                                    return None;
                                }
                                let showing = match step[5] {
                                    Input::Null => None,
                                    value => {
                                        let &[start, end] = super::list(value)? else { return None };
                                        let range = integer::<usize>(start)?..integer::<usize>(end)?;
                                        if range.start > range.end { return None; }
                                        Some(range)
                                    }
                                };
                                let origin = Point { x: number(step[6])?, y: number(step[7])? };
                                let start = steps.len();
                                let editor = crate::find::<crate::text_editor::Kept>(integer(step[1])?)?;
                                let mut editor = editor.0.try_lock().ok()?;
                                let (marks, inks) = editor.shown_marks(showing);
                                let metrics = editor.layout.draw(area, scale, origin, &marks, &inks, &mut steps)?;
                                if matches!(step[8], Input::Null) {
                                    (lines, baseline) = metrics;
                                } else {
                                    let current = rgba(step[8])?;
                                    for step in &mut steps[start..] {
                                        if let HostTextStep::Letters(piece) = step {
                                            piece.color.get_or_insert(current);
                                        }
                                    }
                                }
                            }
                            _ => return None,
                        }
                    }
                    let layout = HostTextLayout { size: Size { width, height }, baseline, lines, steps };
                    if layout.validate() { HostTextEntry::Ready(layout) } else { HostTextEntry::Complex }
                }
            }
            _ => return None,
        };
        if !bad_name {
            out.push((name.to_owned(), generation, entry));
        }
    }
    Some(out)
}

fn hit_poses(page: &loom_runtime::page::Page<'_>, rest: &[Input<'_>]) -> Option<Vec<(u32, [f64; 9])>> {
    let mut poses = Vec::new();
    for pose in rest {
        let Input::List([Input::Int(node), Input::Int(name), matrix @ ..]) = pose else { return None };
        let mut values = [0.; 9];
        if matrix.len() != values.len() { return None; }
        for (dst, &src) in values.iter_mut().zip(matrix) {
            *dst = number(src)?;
            if !dst.is_finite() { return None; }
        }
        if let Some(instance) = resolve(page, *node, *name) { poses.push((instance, values)); }
    }
    Some(poses)
}

fn focus_target(page: &loom_runtime::page::Page<'_>, target: Input<'_>) -> Option<Option<u32>> {
    match target {
        Input::Null => Some(None),
        Input::Int(identity) => Some(Some(instance(page, identity)?)),
        Input::List([Input::Int(node), Input::Int(name)]) => Some(Some(resolve(page, *node, *name)?)),
        _ => None,
    }
}

fn resolve(page: &loom_runtime::page::Page<'_>, node: i64, name: i64) -> Option<u32> {
    let items = page.snapshot().ok()?.session.instances();
    items.iter().enumerate().position(|(i, item)| {
        i64::from(item.node.0) == node && i64::from(crate::mac_display::name(items, i)) == name
    }).map(|at| at as u32)
}

fn write_segments(page: &mut loom_runtime::page::Page<'_>, at: u32, w: &mut Writer) -> Option<()> {
    let frame = page.control_frame(at).ok()?;
    let identity = page.snapshot().ok()?.session.instances().get(at as usize)?.identity;
    let slots = page.strip_slots(identity)?;
    w.floats(&[frame.x, frame.y, frame.width, frame.height])?;
    write_slots(w, &slots)
}

fn write_slots(w: &mut Writer, slots: &[Frame]) -> Option<()> {
    w.count(slots.len())?;
    for s in slots { w.floats(&[s.x, s.y, s.width, s.height])?; }
    Some(())
}

#[test]
fn only_the_cross_of_a_filled_search_is_under_the_pointer() {
    use Input::{Double, Int, List, Null, Text};
    for (field, crosses) in [
        (r#"SearchField("Find", text: $word)"#, true),
        (r#"SearchField("Find", text: $word).secure()"#, true),
        (r#"SearchField("Find", text: $none)"#, false),
        (r#"TextField("Name", text: $word)"#, false),
    ] {
        let id = super::motion_tests::test_page(&format!("state word = \"cat\"\nstate none = \"\"\n{field}"));
        let (node, frame) = super::with_page_snapshot(id, |s| {
            (s.session.instances()[0].node.0, s.layout.layout.tree.n(s.layout.element(0).unwrap()).frame)
        }).unwrap();
        let path = [Int(node.into()), Int(0), Null];
        let at = |x| query(id, &[Text("searchState"), List(&path), Double(x), Double(frame.height / 2.)]).unwrap();
        assert_eq!((at(frame.width - 18.), at(frame.width / 2.)), (vec![crosses.into()], vec![0]), "{field} {frame:?}");
        assert!(crate::free(id));
    }
}

#[test]
fn a_step_of_a_slider_answers_its_next_value_and_nothing_at_the_end() {
    let id = super::motion_tests::test_page(r#"VStack {
    Slider(90, min: 0, max: 100, step: 30).onChange { emit("a", newValue) }.id("slider")
    Slider(90, min: 0, max: 100, step: 30).onChange { emit("a", newValue) }.disabled(true).id("off")
    StepSlider(value: 0, steps: ["One", "Two"]).onChange { emit("a", newValue) }.id("steps")
}"#);
    let step = |name, d| {
        let layer = query(id, &[Input::Text("namedLayer"), Input::Text(name)]).unwrap();
        let identity = Input::Int(i64::from_le_bytes(layer[..8].try_into().unwrap()));
        query(id, &[Input::Text("adjustStep"), identity, Input::Int(d)])
    };
    assert_eq!(step("slider", 1).unwrap(), 100f64.to_le_bytes());
    assert_eq!(step("slider", -1).unwrap(), 60f64.to_le_bytes());
    assert_eq!(step("steps", 1).unwrap(), 1u32.to_le_bytes());
    assert!(step("steps", -1).is_none());
    assert!(step("off", 1).is_none());
    assert!(crate::free(id));
}

#[test]
fn context_hits_keep_the_local_point_and_skip_disabled_rows() {
    let id = super::motion_tests::test_page(r#"state hits = 0
VStack(spacing: 0) {
    Rect().frame(width: 80, height: 40).onMenu { hits += 1 }
    Rect().frame(width: 80, height: 40).onMenu { hits += 1 }.disabled(true)
}"#);
    let hit = |y| query(id, &[Input::Text("menu"), Input::Int(202), Input::Int(y)]);
    let bytes = hit(649).unwrap();
    assert_eq!(f64::from_le_bytes(bytes[12..20].try_into().unwrap()), 32.);
    assert_eq!(f64::from_le_bytes(bytes[20..28].try_into().unwrap()), 9.);
    assert!(hit(692).is_none());
    assert!(crate::free(id));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::motion_tests::test_page;

    #[test]
    fn transition_state_follows_the_drawn_picture_and_stops_at_protected_views() {
        use crate::page::stage::{Reply, Stage, near};
        for protected in [false, true] {
            let guard = if protected { ".preventsCapture()" } else { "" };
            let mut stage = Stage::open(&format!(r#"
                state on = false
                ZStack {{
                    if on {{ Image("a").frame(width: 40, height: 40).id("a").transition("fade/1/linear+blur8|fade/1/linear+blur8") }}
                }}{guard}.fillWidth().fillHeight()
            "#));
            stage.draw(0., &[]);
            stage.draw(1., &[("on", Input::Bool(true))]);
            let owner = Input::Int(stage.identity("a") as i64);
            let pose = |stage: &Stage| query(stage.id, &[Input::Text("transitionState"), owner, Input::Double(4.)]);
            let soft = |stage: &Stage| query(stage.id, &[Input::Text("blurredArt")]).unwrap();
            stage.draw(1.5, &[]);
            let art = stage.art();
            if protected {
                assert!(pose(&stage).is_none());
                assert!(soft(&stage).is_empty());
                assert!(query(stage.id, &[Input::Text("transitionState")]).is_none());
            } else {
                let bytes = pose(&stage).unwrap();
                let [opacity, blur] = Reply(&bytes).numbers();
                near(opacity, 0.5);
                near(blur, 6.);
                assert_eq!(&soft(&stage)[..5], &[1, 0, 0, 0, b'a']);
                assert_eq!(stage.art(), art);
            }
            stage.draw(2.1, &[]);
            stage.art();
            assert!(pose(&stage).is_none());
            stage.draw(3., &[("on", Input::Bool(false))]);
            stage.art();
            stage.draw(3.5, &[]);
            stage.art();
            let opacity = query(stage.id, &[Input::Text("transitionState"), owner, Input::Text("a")]);
            if protected {
                assert!(pose(&stage).is_none());
                assert!(opacity.is_none());
                assert!(soft(&stage).is_empty());
            } else {
                let values = opacity.unwrap();
                assert_eq!(Reply(&values).numbers::<3>(), [1., 0.5, 0.5]);
                let bytes = pose(&stage).unwrap();
                let [opacity, blur, alpha, x, y, width, height] = Reply(&bytes).numbers();
                assert_eq!([alpha, x, y, width, height], [0.5, 80., 80., 40., 40.]);
                near(opacity, 0.5);
                near(blur, 6.);
                assert_eq!(&soft(&stage)[..5], &[1, 0, 0, 0, b'a']);
                assert_eq!(query(stage.id, &[Input::Text("transitionState")]), Some(vec![1, 1, 0, 0, 0]));
            }
            stage.draw(4., &[]);
            assert!(pose(&stage).is_none());
            assert!(soft(&stage).is_empty());
        }
    }

    #[test]
    fn a_lifted_child_outlasts_its_departing_block_until_the_last_frame() {
        use crate::page::stage::Stage;
        for protected in [false, true] {
            let guard = if protected { ".preventsCapture()" } else { "" };
            let mut stage = Stage::open(&format!(r#"
                state on = true
                ZStack {{
                    if on {{
                        ZStack {{
                            Image("text").frame(width: 40, height: 40).id("text").transition("|fade/1/linear+blur8+lift")
                            Image("photo").frame(width: 40, height: 40)
                        }}.scale(0.5).transition("|fade/0.2/linear").id("block")
                    }}
                    Image("next").frame(width: 40, height: 40).id("next")
                }}{guard}.fillWidth().fillHeight()
            "#));
            stage.draw(0., &[]);
            stage.art();
            let block = stage.identity("block") as i64;
            let other = stage.identity("next") as i64;
            let text = Input::Int(stage.identity("text") as i64);
            let lifts = |owner| query(stage.id, &[Input::Text("transitionState"), Input::Int(owner), text]);
            assert_eq!(lifts(block), (!protected).then_some(vec![1]));
            assert_eq!(lifts(other), (!protected).then_some(vec![0]));
            let pose = |stage: &Stage| query(stage.id, &[Input::Text("transitionState"), text, Input::Double(0.)]);
            stage.draw(1., &[("on", Input::Bool(false))]);
            stage.art();
            stage.draw(1.5, &[]);
            stage.art();
            assert_eq!(pose(&stage).is_some(), !protected);
            stage.draw(2.1, &[]);
            stage.art();
            assert!(pose(&stage).is_none());
        }
    }

    #[test]
    fn a_finger_drags_a_slider_at_once_but_waits_on_a_row_inside_a_list() {
        let id = test_page(r#"state v = 0.0
VStack(spacing: 0) {
    Slider(value: $v).frame(width: 80, height: 40)
    Rect().frame(width: 80, height: 40).onDrag { }
}"#);
        use loom_runtime::controls::{Point, gesture::Reach};
        let reach = |y, scroll| crate::window_finger(id, Point { x: 202., y }, scroll);
        assert_eq!(reach(649., true), Some(Reach::Immediate));
        assert_eq!(reach(692., false), Some(Reach::Immediate));
        assert_eq!(reach(692., true), Some(Reach::AfterHold));
        assert_eq!(reach(800., false), Some(Reach::Scroll));
        assert!(crate::free(id));
    }

    #[test]
    fn rows_of_a_short_list_can_be_captured_and_moved() {
        let id = test_page(r#"ScrollView {
            VStack(spacing: 0) {
                for row in ["a", "b", "c"] key row { Rect().frame(width: 40, height: 20).id(row) }
            }
        }.frame(width: 100, height: 200)"#);
        let handle = find::<PageHandle>(id).unwrap();
        {
            let guard = handle.lock().unwrap();
            let snapshot = guard.as_ref().unwrap().page.snapshot().unwrap();
            let rows: Vec<_> = snapshot.session.instances().iter().enumerate().filter_map(|(at, row)| {
                let list = snapshot.layout.element(row.parent? as usize)?;
                Some((list, row.row_index?, snapshot.layout.element(at)?))
            }).collect();
            assert_eq!(rows.len(), 3);
            for (list, index, row) in rows {
                assert!(!snapshot.layout.layout.tree.is_lazy(list) && snapshot.layout.can_follow_row_moves(list));
                let (top, offset, clip) = snapshot.layout.visible_row_place(list, index as usize, row).unwrap();
                assert_eq!((top, offset, clip.height), (f64::from(index) * 20., 0., 1360.));
            }
        }
        assert!(crate::free(id));
    }

    #[test]
    fn placed_frames_publish_a_short_on_move_list_for_external_moves() {
        let id = test_page(r#"VStack(spacing: 0) {
            for row in ["a", "b", "c"] key row {
                Rect().frame(width: 40, height: 20).id(row)
            }.onMove { }
        }"#);
        let (node, list) = crate::with_page_snapshot(id, |snapshot| {
            let item = snapshot.session.instances().iter().find(|item| item.kind == Kind::ForEach as u8).unwrap();
            (item.node.0, item.identity)
        }).unwrap();
        let frames = query(id, &[Input::Text("placedFrames")]).unwrap();
        let node = node.to_le_bytes();
        let start = frames.windows(6).position(|bytes| {
            bytes[..4] == node && bytes[4] == Kind::ForEach as u8 && bytes[5] & 8 != 0
        }).expect("short onMove list has a page instance");
        assert!(frames[start + 6..].windows(8).any(|bytes| bytes == list.0.to_le_bytes()));
        assert_eq!(query(id, &[Input::Text("moveDisplayRow"), Input::Int(list.0 as i64), Input::Int(0), Input::Int(2)]), Some(vec![1]));
        let order = crate::with_page_snapshot(id, |snapshot| snapshot.session.display_order(list).map(<[u32]>::to_vec)).unwrap();
        assert_eq!(order, Some(vec![1, 2, 0]));
        assert!(crate::free(id));
    }

    #[test]
    fn clipped_menu_and_popover_reject_the_next_occupant_of_a_name() {
        let id = test_page(r#"state swapped = false
            ScrollView {
                VStack(spacing: 0) {
                    if swapped { Rect().frame(width: 80, height: 30).id("sticker").onMenu { swapped = false } }
                    else { Rect().frame(width: 80, height: 30).id("sticker").onMenu { swapped = true } }
                    Rect().frame(width: 80, height: 800)
                }
            }.id("list")"#);
        let handle = find::<PageHandle>(id).unwrap();
        let scroll = Input::Int(handle.lock().unwrap().as_ref().unwrap().page.named_instance("list").unwrap().into());
        let present = || {
            let revision = super::super::with_page_snapshot(id, |s| s.revision).unwrap();
            assert!(super::super::page_presented(id, revision));
        };
        let anchor = |old, distance| query(id, &[Input::Text("popoverAnchor"), Input::Text("sticker"), scroll, Input::Double(distance), old]);
        assert!(anchor(Input::Null, 0.).is_none());
        present();
        let a = anchor(Input::Null, 10.).unwrap();
        let number = |at| f64::from_le_bytes(a[at..at + 8].try_into().unwrap());
        assert_eq!(number(40), 20.);
        let receipt = [Input::Int(id as i64), Input::Int(i64::from_le_bytes(a[8..16].try_into().unwrap()))];
        let follow = |distance| anchor(Input::List(&receipt), distance);
        assert_eq!(follow(10.).as_ref(), Some(&a));
        assert!(follow(31.).is_none());
        let menu = |dy| query(id, &[Input::Text("pageMenu"), Input::Double(number(16) + 4.), Input::Double(number(24) + dy), Input::Bool(false), scroll, Input::Double(10.)]).unwrap();
        let hit = menu(4.);
        assert_eq!(hit[0], 2);
        assert_eq!(hit[1..9], a[8..16]);
        assert_eq!(hit[29..61], a[16..48]);
        assert_eq!(menu(25.), [0]);
        super::super::motion_tests::change(id, 2., true);
        assert!(follow(0.).is_none());
        present();
        assert_ne!(anchor(Input::Null, 10.).unwrap()[8..16], a[8..16]);
        let mut reason = Reason::Invalid;
        let mut guard = handle.lock().unwrap();
        assert!(answer(id, guard.as_mut().unwrap(), &[Input::Text("popoverAnchor"), Input::Text("sticker"), scroll, Input::Double(0.), Input::List(&receipt)], &mut reason).is_none());
        assert!(matches!(reason, Reason::Stale));
        drop(guard);
        assert!(crate::free(id));
    }

    #[test]
    fn a_page_answers_the_growth_of_a_menu_with_three_named_parts() {
        let id = test_page("Rect().frame(width: 10, height: 10)");
        let ask = |width: f64, closing| query(id, &[Input::Text("menuGrowth"), Input::Double(20.), Input::Int(-8), Input::Double(36.), Input::Double(36.),
            Input::Double(width), Input::Double(230.), Input::Double(12.), Input::Bool(false), closing]);
        assert!(ask(0., Input::Null).is_none());
        for (closing, start) in [(Input::Null, 0.), (Input::Double(0.25), 0.25)] {
            let answer = ask(250., closing).unwrap();
            let mut at = 0;
            let mut take = |size: usize| { at += size; answer[at - size..at].to_vec() };
            let number = |bytes: Vec<u8>| f64::from_le_bytes(bytes.try_into().unwrap());
            let head = [number(take(8)), number(take(8)), number(take(8))];
            assert_eq!(head[0], start);
            assert!(head[1] > 0. && head[2] > 0.);
            let mut parts = Vec::new();
            for _ in 0..3 {
                let count = u32::from_le_bytes(take(4).try_into().unwrap());
                parts.push((0..count).map(|_| {
                    let size = u32::from_le_bytes(take(4).try_into().unwrap()) as usize;
                    let name = String::from_utf8(take(size)).unwrap();
                    let count = u32::from_le_bytes(take(4).try_into().unwrap());
                    (name, (0..count).map(|_| number(take(8))).collect::<Vec<_>>())
                }).collect::<Vec<_>>());
            }
            assert_eq!(at, answer.len());
            let names = parts.iter().map(|part| part.iter().map(|track| track.0.as_str()).collect::<Vec<_>>()).collect::<Vec<_>>();
            assert_eq!(names, [vec!["x", "y", "scale", "opacity"], vec!["x", "y", "scaleX", "scaleY", "maskWidth", "maskHeight", "maskRadius", "opacity"], vec!["opacity", "scale", "blur"]]);
            assert_eq!(parts[1][4].1, [250.; 2]);
        }
        assert!(crate::free(id));
    }

    #[test]
    fn sliding_sticker_menu_clips_in_scroll_points_before_projection() {
        let id = test_page(r#"ZStack(alignment: .topLeading) { ScrollView {
            VStack(spacing: 0) {
                Rect().frame(width: 60, height: 30).id("sticker").onMenu {}
                Rect().frame(width: 60, height: 200)
            }
        }.frame(width: 80, height: 60).contentInsets(top: 10, bottom: 5).anchor(.topLeading).scale(2).offset(x: 40, y: 50).id("list") }.fillWidth().fillHeight()"#);
        let handle = find::<PageHandle>(id).unwrap();
        let (revision, list) = {
            let live = handle.lock().unwrap();
            let page = &live.as_ref().unwrap().page;
            (page.snapshot().unwrap().revision, page.named_instance("list").unwrap())
        };
        assert!(super::super::page_presented(id, revision));
        let anchor = |dy| query(id, &[Input::Text("popoverAnchor"), Input::Text("sticker"), Input::Int(list.into()), Input::Double(dy)]);
        let rect = |bytes: &[u8]| [0, 8, 16, 24].map(|at| f64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()));
        let [x, y, width, height] = rect(&anchor(0.).unwrap());
        assert_eq!([width, height], [120., 60.]);
        assert_eq!(rect(&anchor(15.).unwrap()), [x, y - 20., width, 50.]);
        let menu = |py| query(id, &[Input::Text("pageMenu"), Input::Double(x + 4.), Input::Double(py),
            Input::Bool(false), Input::Int(list.into()), Input::Double(15.)]).unwrap();
        assert_eq!(menu(y - 21.), [0]);
        let hit = menu(y - 19.);
        assert_eq!(hit[0], 2);
        assert_eq!(rect(&hit[29..61]), [x, y - 20., width, 50.]);
        assert!(anchor(40.).is_none());
        assert!(crate::free(id));
    }

    #[test]
    fn a_popover_points_at_the_part_that_every_clip_and_the_window_leave() {
        use crate::page::stage::{Reply, Stage};
        let mut stage = Stage::open(r#"
            state targetHidden = false
            state scrollHidden = false
            state clipWidth = 50
            ZStack(alignment: .topLeading) {
                ScrollView {
                    Group {
                        if true {
                            ZStack(alignment: .topLeading) {
                                Rect().frame(width: 60, height: 60).offset(x: 10, y: 10).hidden(targetHidden).id("target")
                            }.frame(width: clipWidth, height: 90).clip().offset(x: -20)
                        }
                    }
                }.frame(width: 90, height: 40).offset(x: 20).hidden(scrollHidden)
            }.fillWidth().fillHeight()
        "#);
        let mut time = 0.;
        let mut anchor = |size, values: &[(&str, Input<'_>)]| {
            stage.size = size;
            time += 1.;
            stage.draw(time, values);
            let revision = stage.page(|live| live.page.snapshot().unwrap().revision);
            assert!(crate::page::page_presented(stage.id, revision));
            query(stage.id, &[Input::Text("popoverAnchor"), Input::Text("target"), Input::Null, Input::Int(0)])
                .map(|rect| Reply(&rect).numbers::<4>())
        };
        let window = [200., 200.];
        let whole = Some([20., 10., 30., 30.]);
        assert_eq!(anchor(window, &[]), whole);
        assert_eq!(anchor([25., 15.], &[]), Some([20., 10., 5., 5.]));
        assert_eq!(anchor(window, &[("clipWidth", Input::Int(20))]), None);
        assert_eq!(anchor(window, &[("clipWidth", Input::Int(50))]), whole);
        for state in ["targetHidden", "scrollHidden"] {
            assert_eq!(anchor(window, &[(state, Input::Bool(true))]), None, "{state}");
            assert_eq!(anchor(window, &[(state, Input::Bool(false))]), whole, "{state}");
        }
    }

    #[test]
    fn popover_anchor_follows_the_visible_slice_during_scroll() {
        use crate::page::stage::Reply;
        let id = test_page(r#"ScrollView {
            VStack(spacing: 0) {
                Rect().frame(width: 20, height: 20).id("target")
                Rect().frame(width: 20, height: 240)
            }
        }.frame(width: 100, height: 80).id("list")"#);
        let handle = find::<PageHandle>(id).unwrap();
        let list = handle.lock().unwrap().as_ref().unwrap().page.named_instance("list").unwrap();
        let anchor = |distance, receipt| query(id, &[
            Input::Text("popoverAnchor"), Input::Text("target"), Input::Int(list as i64), Input::Double(distance), receipt,
        ]);
        let presented = |distance| query(id, &[Input::Text("rect"), Input::Text("target"), Input::Bool(true), Input::Int(list as i64), Input::Double(distance)])
            .map(|rect| f64::from_le_bytes(rect[8..16].try_into().unwrap()));
        let revision = || query(id, &[Input::Text("revision")]).unwrap();
        let before = revision();
        assert_eq!(presented(0.), None);
        assert!(super::super::page_presented(id, u64::from_le_bytes(before.clone().try_into().unwrap())));
        let top = presented(0.).unwrap();
        assert_eq!(presented(10.), Some(top - 10.));
        assert_eq!(presented(25.), Some(top - 25.));
        assert_eq!(presented(0.), Some(top));
        assert_eq!(revision(), before);
        let initial = anchor(0., Input::Null).unwrap();
        let identity = i64::from_le_bytes(initial[8..16].try_into().unwrap());
        let receipt = [Input::Int(id as i64), Input::Int(identity)];
        let held = Input::List(&receipt);
        let [x, y, width, _] = Reply(&initial[16..]).numbers::<4>();
        assert_eq!(Reply(&anchor(0., held).unwrap()[16..]).numbers::<4>(), [x, top, width, 20.]);
        assert_eq!(Reply(&anchor(10., held).unwrap()[16..]).numbers::<4>(), [x, y, width, 10.]);
        assert_eq!(anchor(25., held), None);
        assert_eq!(anchor(25., Input::Null), None);
        assert_eq!(anchor(0., Input::Null), Some(initial));
        assert!(crate::free(id));
    }

    #[test]
    fn glass_press_stops_at_the_nearest_pane_or_the_first_transparent_branch() {
        use loom_runtime::controls::page::GlassPress;
        let nested = r#"ZStack {
            ZStack { Rect().frame(width: 30, height: 30).onTap { } }
                .frame(width: 60, height: 60).glass(interactive: true)
        }.frame(width: 90, height: 90).glass(interactive: true)"#;
        let child = "Rect().frame(width: 30, height: 30).glass(interactive: true, ancestorPress: true)";
        for (source, width) in [
            (nested.to_owned(), Some(60.)),
            (nested.replace("60).glass", "60).disabled(true).glass"), None),
            (format!("ZStack {{ if true {{ {child} }}
{child}.disabled(true) }}.onTap {{ }}"), Some(30.)),
            (format!("ZStack {{ ZStack {{ {child} }} }}.onTap {{ }}"), Some(0.)),
            (format!("ZStack {{ {child} }}.disabled(true).onTap {{ }}"), None),
        ] {
            let id = test_page(&source);
            let handle = find::<PageHandle>(id).unwrap();
            {
                let mut guard = handle.lock().unwrap();
                let page = &mut guard.as_mut().unwrap().page;
                let answer = page.glass_press(Point { x: 210., y: 680. }).unwrap();
                let actual = match answer {
                    GlassPress::Glass(at) => Some(page.control_frame(at).unwrap().width),
                    GlassPress::Outside(_) => Some(0.),
                    GlassPress::Nobody => None,
                };
                assert_eq!(actual, width, "{source}");
            }
            assert!(crate::free(id));
        }
    }

    #[test]
    fn native_editor_hover_keeps_the_page_cursor_and_platform_press() {
        use loom_runtime::controls::page::PointerRoute;
        let id = test_page(r#"state q = ""
SearchField("Search", text: $q).fillWidth().fillHeight()"#);
        let handle = find::<PageHandle>(id).unwrap();
        {
            let mut guard = handle.lock().unwrap();
            let page = &mut guard.as_mut().unwrap().page;
            let inside = Point { x: 10., y: 10. };
            assert!(page.pointer_route(inside, false).unwrap() == PointerRoute::Page);
            assert_eq!(page.cursor_at(inside, true).unwrap(), Some("iBeam"));
            assert!(page.pointer_route(inside, true).unwrap() == PointerRoute::Platform);
        }
        assert!(crate::free(id));
    }

    #[test]
    fn hit_queries_keep_front_to_back_order_and_local_points_after_an_interrupted_walk() {
        let id = test_page(r#"ZStack(alignment: .topLeading) {
            Rect().fillWidth().fillHeight().id("back")
            Rect().frame(width: 60, height: 60).offset(x: 10, y: 5).id("front")
        }.fillWidth().fillHeight().id("root")"#);
        let handle = find::<PageHandle>(id).unwrap();
        let point = Point { x: 25., y: 20. };
        let mut targets = Writer(Vec::new());
        let mut rows = Writer(Vec::new());
        let mut ids = Writer(Vec::new());
        {
            let mut guard = handle.lock().unwrap();
            let page = &mut guard.as_mut().unwrap().page;
            let hits = page.hits_at(point).unwrap();
            let snapshot = page.snapshot().unwrap();
            assert_eq!(hits.len(), 3);
            let back = hits[1].instance;
            for (hit, (expected, x, y)) in hits.into_iter().zip([("front", 15., 15.), ("back", 25., 20.), ("root", 25., 20.)]) {
                let at = hit.instance as usize;
                let item = &snapshot.session.instances()[at];
                let name = snapshot.layout.id(snapshot.session, snapshot.layout.element(at).unwrap());
                assert_eq!((name.as_ref(), hit.point.x, hit.point.y), (expected, x, y));
                ids.string(&name).unwrap();
                for (reply, node) in [(&mut targets, true), (&mut rows, false)] {
                    reply.u64(item.identity.0).unwrap();
                    if node { reply.u32(item.node.0).unwrap(); }
                    reply.floats(&[hit.point.x, hit.point.y]).unwrap();
                }
            }
            let pose = [1., 0., 0., 0., 1., 0., 200., 0., 1.];
            assert!(page.visit_transformed_hits(point, &[(back, pose)], |_, _, _| None).is_err());
        }
        for (kind, expected) in [("hitTargets", targets), ("hitRows", rows), ("hitIDs", ids)] {
            let at = |x| query(id, &[Input::Text(kind), Input::Double(x), Input::Double(point.y)]).unwrap();
            assert!(at(-100.).is_empty());
            assert_eq!(at(point.x), expected.0);
        }
        assert!(crate::free(id));
    }

    #[test]
    fn page_hover_follows_depth_order_and_source_order_on_ties() {
        use loom_runtime::controls::page::PointerRoute;
        for (z, expected) in [(1, "pointingHand"), (0, "resizeLeftRight")] {
            let id = test_page(&format!(r#"meta hitTestDepthContainer = "root"
ZStack {{
    Rect().fillWidth().fillHeight().cursor("pointingHand").zIndex({z})
    Rect().fillWidth().fillHeight().cursor("resizeLeftRight")
}}.fillWidth().fillHeight().id("root")"#));
            let handle = find::<PageHandle>(id).unwrap();
            {
                let mut guard = handle.lock().unwrap();
                let page = &mut guard.as_mut().unwrap().page;
                let inside = Point { x: 10., y: 10. };
                assert!(page.pointer_route(inside, false).unwrap() == PointerRoute::Page);
                assert_eq!(page.cursor_at(inside, true).unwrap(), Some(expected));
            }
            assert!(crate::free(id));
        }
    }

    #[test]
    fn named_editor_lookup_works_before_the_first_frame() {
        let document = crate::page::motion_tests::test_document(r#"state note = "one"
VStack {
    TextField("First").id("first")
    VStack { TextField("Hidden").id("note") }.hidden(true)
    VStack { TextField("Note", text: $note).id("note") }.id("group")
}"#);
        let id = crate::page::host::tests::deferred_document(&document, 1);
        let fields = query(id, &[Input::Text("fieldOrder")]).unwrap();
        assert_eq!(fields.len(), 24);
        assert_eq!(query(id, &[Input::Text("fieldOrder"), Input::Text("note"), Input::Bool(false)]).unwrap(), fields[16..]);
        assert_eq!(query(id, &[Input::Text("firstEditor"), Input::Text("group")]).unwrap(), fields[16..]);
        assert!(crate::free(id));
    }

    #[test]
    fn field_lookup_prefers_a_visible_secret_binding_and_keeps_disabled_fields_addressable() {
        let id = test_page(r#"VStack {
    TextField("Plain").id("pin")
    TextField("Other").id("other").disabled(true)
    VStack { CodeField(count: 4).secretField("pin") }.hidden(true)
    CodeField(count: 4).secretField("pin").id("code")
    TimePicker(time: 600).id("time")
}"#);
        let field = |name, secret| query(id, &[Input::Text("fieldOrder"), Input::Text(name), Input::Bool(secret)]).unwrap();
        let code = query(id, &[Input::Text("firstEditor"), Input::Text("code")]).unwrap();
        assert_eq!(code.len(), 8);
        assert_eq!(field("pin", true), code);
        assert_eq!(field("pin", false), code);
        assert_eq!(field("other", false).len(), 8);
        assert!(field("other", true).is_empty());
        assert!(field("time", false).is_empty());
        assert!(field("missing", false).is_empty());
        assert!(crate::free(id));
    }

    #[test]
    fn named_focus_resolves_the_visible_editor_inside_its_container() {
        let id = test_page(r#"state p = 0
VStack {
    TextField("Locked").disabled(true).id("locked")
    VStack { TextField("Hidden").id("hidden") }.hidden(true)
    Pager(selection: $p) {
        VStack { CodeField(count: 4).id("code").focusable(false) }.id("group")
        VStack { TextField("Other").id("other") }
    }
    TextField("Last").id("last")
}"#);
        let named = |name| query(id, &[Input::Text("firstEditor"), Input::Text(name)]).unwrap();
        let code = named("code");
        assert_eq!(code.len(), 8);
        assert_eq!(named("group"), code);
        {
            use loom_runtime::controls::typing::InputTarget;
            let handle = find::<PageHandle>(id).unwrap();
            let mut guard = handle.try_lock().unwrap();
            let page = &mut guard.as_mut().unwrap().page;
            assert_eq!(page.find_target(InputTarget::Name("group")).unwrap(), None);
            assert!(page.find_target(InputTarget::Name("code")).unwrap().is_some());
        }
        assert_eq!(named(""), code);
        for name in ["locked", "hidden", "other", "missing"] {
            assert!(named(name).is_empty(), "{name}");
        }
        let step = query(id, &[Input::Text("keyboardStep"), Input::Bool(true), Input::Bool(true), Input::Null]).unwrap();
        assert_eq!(step[0], 0);
        assert_eq!(step[1..], named("last"));
        assert_eq!(query(id, &[Input::Text("firstEditor")]).unwrap(), named("last"));
        assert!(crate::free(id));
    }

    #[test]
    fn field_navigation_wraps_and_skips_buttons_and_hidden_pages() {
        let id = test_page(r#"state p = 0
state q = ""
VStack {
    TextField("First", text: $q).frame(width: 120, height: 24).id("first")
    Rect().frame(width: 40, height: 20).onTap { }
    Pager(selection: $p) {
        TextField("Second", text: $q).frame(width: 120, height: 24).id("second")
        TextField("Hidden", text: $q).frame(width: 120, height: 24)
    }
}"#);
        let fields = query(id, &[Input::Text("fieldOrder")]).unwrap();
        assert!(fields.len() >= 16);
        let first = i64::from_le_bytes(fields[..8].try_into().unwrap());
        let step = |forward, from| query(id, &[Input::Text("keyboardStep"), Input::Bool(true), Input::Bool(forward), from]).unwrap();
        let next = step(true, Input::Int(first));
        assert_eq!(next[0], 1);
        assert_eq!(next[1..], fields[8..16]);
        assert_eq!(step(false, Input::Int(first)), next);
        let second = i64::from_le_bytes(fields[8..16].try_into().unwrap());
        let wrapped = step(true, Input::Int(second));
        assert_eq!((wrapped[0], &wrapped[1..]), (1, &fields[..8]));
        assert_eq!(step(false, Input::Int(second)), wrapped);
        assert_eq!(step(true, Input::Null)[1..], fields[..8]);
        assert!(crate::free(id));
    }

    #[test]
    fn token_time_and_code_fields_share_the_hosted_editor_order_and_locals() {
        let id = test_page(r#"state q = ""
VStack {
    SearchField("Search", text: $q)
    for label in ["A", "B"] key label { TokenField(label, text: $q, tokens: []).frame(width: 180) }
    TextField("Plain", text: $q)
    TimePicker(time: ["hours": 12, "minutes": 5, "seconds": nil])
    CodeField(count: 5).secretField("auth")
    KeyEntry(text: "a", selection: 1)
}"#);
        let handle = find::<PageHandle>(id).unwrap();
        let mut order = Vec::new();
        let mut tokens = Vec::new();
        {
            let guard = handle.lock().unwrap();
            let session = guard.as_ref().unwrap().page.snapshot().unwrap().session;
            for (index, item) in session.instances().iter().enumerate() {
                if matches!(Kind::from_code(item.kind), Some(Kind::TextField | Kind::SearchField | Kind::TokenField | Kind::TimePicker | Kind::CodeField | Kind::KeyEntry)) {
                    order.extend_from_slice(&item.identity.0.to_le_bytes());
                }
                if item.kind == Kind::TokenField as u8 {
                    tokens.push((index, item.node.0));
                }
            }
        }
        assert_eq!(tokens.len(), 2);
        assert_eq!(query(id, &[Input::Text("fieldOrder")]).unwrap(), order);
        for (index, node) in tokens {
            let field = query(id, &[Input::Text("field"), Input::Int(index as i64)]).unwrap();
            assert_eq!(field[..4], node.to_le_bytes());
            assert_ne!(field[4..8], [0; 4]);
        }
        assert!(crate::free(id));
    }

    #[test]
    fn a_field_is_busy_with_everything_around_it() {
        let id = test_page(r#"VStack {
            VStack { CodeField(count: 4) }.busy(true)
            KeyEntry(text: "1").busy(true)
            VStack { TimePicker(time: 600) }.busy(false)
        }"#);
        let order = query(id, &[Input::Text("fieldOrder")]).unwrap();
        let busy = |field| query(id, &[Input::Text("isBusy"), Input::Int(field)]);
        let fields: Vec<_> = order.chunks(8).map(|field| busy(i64::from_le_bytes(field.try_into().unwrap())).unwrap()).collect();
        assert_eq!(fields, [[1], [1], [0]]);
        assert!(busy(-1).is_none());
        assert!(crate::free(id));
    }

    #[test]
    fn the_rows_of_a_record_share_one_copy_of_it_in_the_tree() {
        let items = (0..200).map(|i| format!(r#"["id": "{i}", "width": {i}]"#)).collect::<Vec<_>>().join(", ");
        let id = test_page(&format!(r#"state groups = [["id": "a", "mark": "shared group", "items": [{items}]]]
VStack {{
    for group in groups key group.id {{
        for item in group.items key item.id {{ ZStack {{ Rect().frame(width: item.width, height: 2) }} }}
    }}
}}"#));
        let tree = query(id, &[Input::Text("elements"), Input::Null]).unwrap();
        assert_eq!(tree.windows(12).filter(|part| part == b"shared group").count(), 1, "once for all of its rows");
        assert!(crate::free(id));
    }

    #[test]
    fn inspect_page_walks_in_display_order_and_resumes_after_the_limit() {
        let id = test_page(r#"VStack {
            Rect().frame(height: 10).id("first")
            VStack { Rect().frame(height: 12).id("absent") }.hidden(true)
            Rect().frame(height: 14).id("second")
        }.id("top")"#);
        let inspect = |skip, limit, details| query(id, &[Input::Text("inspect"), Input::Int(skip), Input::Int(limit), Input::Bool(details)]).unwrap();
        let first = inspect(0, 2, false);
        let next = i64::from(u32::from_le_bytes(first[..4].try_into().unwrap()));
        let has = |packet: &[u8], text: &str| packet.windows(text.len()).any(|part| part == text.as_bytes());
        assert_eq!(next, 2);
        assert!(has(&first, "top") && has(&first, "first") && !has(&first, "second"));
        let last = inspect(next, 32, false);
        assert_eq!(&last[..4], &[0; 4]);
        assert!(has(&last, "second") && !has(&last, "first") && !has(&last, "absent"));
        assert!(has(&inspect(0, 32, true), "absent"));
        assert!(crate::free(id));
    }

    #[test]
    fn a_spoken_row_survives_layout_without_retaining_its_neighbors() {
        let items = (0..80).map(|i| format!("row-{i}")).collect::<Vec<_>>();
        let source = r#"ScrollView {
    List(spacing: 0) {
        for item in items key item { Rect().frame(height: 40).fillWidth().id(item) }
    }
}.frame(width: 180, height: 100)"#;
        let id = test_page(&format!("state items = {items:?}\n{source}"));
        let built = |name| query(id, &[Input::Text("lentRow"), Input::Text(name)]).is_some();
        assert!(!built("row-70"));
        assert!(query(id, &[Input::Text("keepSpokenRow"), Input::Text("row-70")]).is_some());
        let handle = find::<PageHandle>(id).unwrap();
        for dark in [false, true, false] {
            {
                let mut guard = handle.lock().unwrap();
                let live = guard.as_mut().unwrap();
                let surface = super::super::Surface { dark, ..live.surface };
                super::super::perform(live, surface, &[], &[], super::super::Output::Advance).unwrap();
            }
            assert!(built("row-0") && built("row-70"));
            assert!(!built("row-69") && !built("row-71"));
        }
        assert!(crate::free(id));
    }

    #[test]
    fn rendered_rows_skip_empty_branches_before_the_first_view() {
        let id = test_page(r#"state showPrefix = false
state items = ["row-1", "row-2"]
ScrollView {
    List(spacing: 0) {
        for item in items key item {
            if showPrefix { Rect().frame(height: 10).fillWidth() }
            HStack { Rect() }.frame(height: 50).fillWidth().id(item)
        }
    }
}.fillWidth().fillHeight()"#);
        let handle = find::<PageHandle>(id).unwrap();
        for dark in [false, true] {
            {
                let mut guard = handle.lock().unwrap();
                let live = guard.as_mut().unwrap();
                let surface = super::super::Surface { dark, viewport: super::super::Size { width: 300., height: 120. }, ..live.surface };
                super::super::perform(live, surface, &[], &[], super::super::Output::Advance).unwrap();
            }
            let rows = query(id, &[Input::Text("renderedRows")]).unwrap();
            for key in ["row-1", "row-2"] {
                let frame = query(id, &[Input::Text("rect"), Input::Text(key), Input::Bool(true)]).unwrap();
                assert!(rows.windows(frame.len()).any(|part| part == frame));
                let layer = query(id, &[Input::Text("namedLayer"), Input::Text(key)]).unwrap();
                let identity = i64::from_le_bytes(layer[..8].try_into().unwrap());
                assert_eq!(query(id, &[Input::Text("rect"), Input::Int(identity)]).unwrap(), frame);
                let node = u32::from_le_bytes(layer[8..12].try_into().unwrap());
                let ordinal = u32::from_le_bytes(layer[12..16].try_into().unwrap());
                assert_eq!(query(id, &[Input::Text("rect"), Input::Int(node.into()), Input::Int(ordinal.into())]).unwrap(), frame);
            }
        }
        assert!(crate::free(id));
    }

    #[test]
    fn backing_uses_media_identities_only_from_the_requested_branch() {
        let id = test_page(r#"VStack {
            HStack { Media("one").id("inside") }.id("row")
            Media("two").id("outside")
        }"#);
        let named = |key| query(id, &[Input::Text("namedLayer"), Input::Text(key)]).unwrap();
        let slots = |key| query(id, &[Input::Text("mediaInside"), Input::Text(key)]).unwrap();
        assert_eq!(slots("row"), named("inside")[..8]);
        assert_eq!(slots("outside"), named("outside")[..8]);
        let layer = named("inside");
        let address = layer[8..].chunks_exact(4).map(|v| Input::Int(i64::from(u32::from_le_bytes(v.try_into().unwrap())))).collect::<Vec<_>>();
        assert_eq!(query(id, &[Input::Text("mediaInside"), Input::List(&address)]).unwrap(), slots("row"));
        let row = i64::from_le_bytes(named("row")[..8].try_into().unwrap());
        assert_eq!(query(id, &[Input::Text("mediaInside"), Input::Int(row)]).unwrap(), slots("row"));
        assert!(crate::free(id));
    }

    #[test]
    fn playback_follows_the_containing_row_not_the_media_or_another_row() {
        let id = test_page(r#"VStack(spacing: 0) {
            ZStack { Media("one").frame(width: 10, height: 10).id("a") }.frame(height: 40).id("row")
            ZStack { Media("two").frame(width: 10, height: 10).id("b") }.frame(height: 40).id("row")
        }"#);
        let key = |name| {
            let bytes = query(id, &[Input::Text("namedLayer"), Input::Text(name)]).unwrap();
            i64::from_le_bytes(bytes[..8].try_into().unwrap())
        };
        let (a, b) = (key("a"), key("b"));
        let keys = [Input::List(&[Input::Int(a), Input::Text("row")]), Input::List(&[Input::Int(b), Input::Text("row")])];
        let frame = query(id, &[Input::Text("rect"), Input::Text("a"), Input::Bool(true)]).unwrap();
        let top = f64::from_le_bytes(frame[8..16].try_into().unwrap()) - 15.;
        let visible = |y| query(id, &[Input::Text("visiblePlayback"), Input::List(&keys), Input::Int(0), Input::Double(y), Input::Int(1000), Input::Int(1), Input::Int(0), Input::Int(0)]).unwrap();
        assert_eq!(visible(top + 39.), a.to_le_bytes());
        assert_eq!(visible(top + 40.), b.to_le_bytes());
        assert!(visible(top + 80.).is_empty());
        assert!(crate::free(id));
    }

    #[test]
    fn playback_tracks_the_visible_edge_when_a_host_moves_a_pin() {
        let id = test_page(r#"VStack {
            ZStack { Media("video").frame(width: 10, height: 10).id("movie") }.frame(height: 40).id("pin")
        }"#);
        let key = |name| {
            let bytes = query(id, &[Input::Text("namedLayer"), Input::Text(name)]).unwrap();
            i64::from_le_bytes(bytes[..8].try_into().unwrap())
        };
        let (pin, movie) = (key("pin"), key("movie"));
        let viewport = query(id, &[Input::Text("rect"), Input::Text("pin"), Input::Bool(true)]).unwrap();
        let y = f64::from_le_bytes(viewport[8..16].try_into().unwrap());
        let players = [Input::List(&[Input::Int(movie), Input::Text("pin")])];
        let visible = || query(id, &[Input::Text("visiblePlayback"), Input::List(&players), Input::Int(0), Input::Double(y), Input::Int(1000), Input::Int(40), Input::Int(0), Input::Int(0)]).unwrap();
        assert_eq!(visible(), movie.to_le_bytes());
        let position = |shift: Option<i64>| {
            let handle = crate::find::<crate::page::PageHandle>(id).unwrap();
            let mut guard = handle.lock().unwrap();
            let layer = loom_runtime::identity::InstanceId(pin as u64);
            guard.as_mut().unwrap().page.position_pins(shift.map(|y| (layer, y as f64)).into_iter().collect()).unwrap();
        };
        for shift in [40_i64, 39, -40, -39] {
            position(Some(shift));
            assert_eq!(visible().is_empty(), shift.abs() == 40);
        }
        position(None);
        assert_eq!(visible(), movie.to_le_bytes());
        assert!(crate::free(id));
    }

    #[test]
    fn secure_hosts_expose_only_control_labels_and_no_values() {
        let id = test_page(r#"state word = "hidden entry"
        VStack {
            Rect().frame(width: 100, height: 20).accessibilityLabel("Volume").accessibilityValue("hidden value").onTap { emit("choose") }
            TextField("Password", text: $word).frame(width: 100, height: 20)
        }"#);
        let bytes = query(id, &[Input::Text("protectedAccess"), Input::Int(0), Input::Int(0), Input::Int(420), Input::Int(1360)]).unwrap();
        assert!(crate::free(id));
        assert!(bytes.windows(8).any(|part| part == b"Password"));
        assert!(bytes.windows(6).any(|part| part == b"Volume"));
        assert!(!bytes.windows(6).any(|part| part == b"hidden"));
        assert_eq!(bytes.len(), 12 + u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize);
    }

    #[test]
    fn a_hidden_wallpaper_stops_drawing_before_its_clock_is_released() {
        use crate::page::stage::Stage;
        let mut stage = Stage::open(r##"state phase = 0
            state shown = true
            ZStack { if shown { Rect().gradient(colors: ["#7FA381", "#FFF5C5", "#336F55", "#FBE37D"], type: "wallpaper", phase: phase).frame(width: 60, height: 60) } }"##);
        let counts = |stage: &Stage| {
            let data = query(stage.id, &[Input::Text("wallpaperCounts")]).unwrap();
            let mut reply = crate::page::stage::Reply(&data);
            (reply.count(), reply.count())
        };
        stage.draw(0., &[]);
        assert_eq!(counts(&stage), (1, 1));
        stage.draw(1., &[("phase", Input::Int(1))]);
        stage.draw(1.4, &[]);
        stage.draw(1.5, &[]);
        stage.draw(2., &[("shown", Input::Bool(false))]);
        assert_eq!(counts(&stage), (0, 1));
        stage.size[0] += 1.;
        stage.draw(3., &[]);
        assert_eq!(counts(&stage), (0, 0));
    }

    #[test]
    fn protected_groups_hide_path_and_shader_observations() {
        use crate::page::stage::Stage;
        use Input::Text;
        let mut stage = Stage::open(r##"VStack {
            Path("M0 0 L10 0 L10 10 Z").border("#3366cc", 2).frame(width: 40, height: 40).id("edge")
            MetalView("blob", animated: true).frame(width: 60, height: 60).id("fill")
        }.preventsCapture()"##);
        stage.draw(0., &[]);
        assert!(query(stage.id, &[Text("pathCommands"), Text("edge")]).is_none());
        assert!(query(stage.id, &[Text("shaderSeconds"), Text("fill")]).is_none());
    }

    #[test]
    fn path_commands_distinguish_the_fill_from_the_stroke() {
        use crate::page::stage::Stage;
        use Input::Text;
        let mut stage = Stage::open(r##"VStack {
            Path("M0 0 L10 0 L10 10 Z").border("#3366cc", 2).frame(width: 40, height: 40).id("edge")
            Path("M0 0 L10 0 L10 10 Z").fill("#3366cc").border("#22aa55", 1).frame(width: 40, height: 40).id("both")
        }"##);
        stage.draw(0., &[]);
        let paths = |id| crate::with_page_snapshot(id, |s| {
            s.display.drawing().unwrap().paths.iter().filter_map(|path| path.text().cloned()).collect::<Vec<_>>()
        }).unwrap();
        let original = paths(stage.id);
        assert!(!original.is_empty());
        for now in [0.1, 0.2] {
            stage.draw(now, &[]);
            let retained = paths(stage.id);
            assert_eq!(retained.len(), original.len());
            assert!(retained.iter().zip(&original).all(|(a, b)| std::sync::Arc::ptr_eq(a, b)));
        }
        let commands = |name| query(stage.id, &[Text("pathCommands"), Text(name)]);
        assert_eq!(commands("edge").unwrap(), [0, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(commands("both").unwrap(), [1, 0, 0, 0, 2, 0, 0, 0]);
        assert!(commands("missing").is_none());
    }

    #[test]
    fn shader_observations_follow_the_named_fill_and_the_effect_lifetime() {
        use crate::page::stage::Stage;
        use Input::{Bool, Text};
        let mut stage = Stage::open(r#"state on = true
            VStack {
                MetalView("blob", animated: true).frame(width: 60, height: 60).id("fill")
                Rect().frame(width: 60, height: 40).shader(on ? "wave" : null, animated: true)
            }"#);
        stage.draw(0., &[]);
        stage.draw(0.5, &[]);
        assert_eq!(query(stage.id, &[Text("shaderSeconds"), Text("fill")]).unwrap(), 0.5f64.to_le_bytes());
        assert!(query(stage.id, &[Text("shaderSeconds"), Text("unknown")]).is_none());
        assert_eq!(query(stage.id, &[Text("effectClockCount")]).unwrap(), 1u32.to_le_bytes());
        stage.draw(1., &[("on", Bool(false))]);
        assert_eq!(query(stage.id, &[Text("effectClockCount")]).unwrap(), 0u32.to_le_bytes());
    }

    #[test]
    fn the_clock_of_a_fill_stops_and_goes_on_where_it_stood() {
        use crate::page::stage::{Reply, Stage, near};
        use Input::{Bool, Double, Text};
        let frame = |stage: &mut Stage, now: f64, changes: &[(&str, Input<'_>)], seconds: f64, moves: bool| {
            assert_eq!(stage.draw(now, changes).is_some(), moves, "{now}");
            near(Reply(&query(stage.id, &[Text("shaderSeconds"), Text("fill")]).unwrap()).number(), seconds);
        };
        let mut stage = Stage::open(r#"state moving = true
            MetalView("blob", "red", [7], animated: moving).frame(width: 60, height: 60).id("fill")"#);
        frame(&mut stage, 5., &[], 0., true);
        frame(&mut stage, 5.5, &[], 0.5, true);
        frame(&mut stage, 9., &[("moving", Bool(false))], 0.5, false);
        frame(&mut stage, 20., &[("moving", Bool(true))], 0.5, true);
        frame(&mut stage, 20.25, &[], 0.75, true);
        for name in ["aurora", "meshGradient", "blob"] {
            let mut stage = Stage::open(&format!(r#"MetalView("{name}", animated: true).frame(width: 60, height: 60).id("fill")"#));
            frame(&mut stage, 0., &[], 0., true);
            frame(&mut stage, 0.5, &[], 0.5, true);
            stage.reduces_motion = true;
            frame(&mut stage, 2., &[], 0.5, false);
        }
        let mut stage = Stage::open(r#"state moving = true
            state speed = 0.0
            MetalView("blob", "red", [7], animated: moving, clock: ["speed": speed]).frame(width: 60, height: 60).id("fill")"#);
        for (now, changes, seconds, moves) in [
            (10., &[][..], 0., false), (12., &[], 0., false),
            (20., &[("speed", Double(2.))], 0., true), (20.0625, &[], 0.125, true),
            (20.125, &[("speed", Double(0.5))], 0.25, true), (20.1875, &[], 0.28125, true),
            (21., &[("moving", Bool(false))], 0.28125, false),
            (30., &[("moving", Bool(true))], 0.28125, true), (30.0625, &[], 0.3125, true),
            (30.125, &[("speed", Double(0.))], 0.34375, false), (40., &[], 0.34375, false),
        ] {
            frame(&mut stage, now, changes, seconds, moves);
        }
    }

    #[test]
    fn shader_texture_checks_the_named_layer_and_its_branch() {
        let id = test_page(r#"VStack {
            Rect().frame(width: 8, height: 8).id("art")
            ZStack { Rect().id("hidden") }.hidden(true)
            ZStack { Rect().preventsCapture() }.id("protected")
            ZStack { TextField("Password").secretField("pin") }.id("secret")
            ZStack { Rect().id("reader") }.id("around")
        }"#);
        let allowed = |source, consumer| {
            query(id, &[Input::Text("textureSource"), Input::Text(source), Input::Text(consumer)]) == Some(vec![0])
        };
        assert!(allowed("art", "reader"));
        assert!(allowed("art", ""));
        for source in ["missing", "hidden", "protected", "secret", "reader", "around"] {
            assert!(!allowed(source, "reader"), "{source}");
        }
        assert!(!allowed("reader", "around"));
        assert!(!allowed("art", "unknown"));
        assert!(crate::free(id));
    }

    #[test]
    fn presentation_uses_the_mounted_occurrence_and_its_local_point() {
        use Input::{Int, Text};
        let id = test_page(r#"HStack(spacing: 0) {
            Rect().fill(.accent).frame(width: 60, height: 60).id("plain")
            Rect().fill(.accent).frame(width: 60, height: 60).id("raised").aboveNatives()
        }"#);
        let key = |name| {
            let bytes = query(id, &[Text("lentRow"), Text(name)]).unwrap();
            i64::from_le_bytes(bytes[..8].try_into().unwrap())
        };
        let hit = |owner, x| query(id, &[Text("presentation"), Int(owner), Int(x), Int(10)]);
        let (plain, raised) = (key("plain"), key("raised"));
        assert_eq!(hit(plain, 10).unwrap()[8], 0);
        assert_eq!(hit(raised, 10).unwrap()[8], 1);
        assert_eq!(hit(raised, 70).unwrap()[8], 0);
        assert_eq!(hit(-1, 10), None);
        assert!(crate::free(id));
    }

    #[test]
    fn named_surfaces_follow_clips_and_exclude_hidden_or_protected_layers() {
        let id = test_page(r#"ZStack(alignment: .topLeading) {
            ZStack(alignment: .topLeading) {
                Rect().frame(width: 30, height: 30).background(.accent).offset(x: 20).id("photo")
                Rect().frame(width: 8, height: 8).id("badge")
            }.frame(width: 40, height: 40).clip().id("row")
            ZStack { Rect().id("hidden") }.opacity(0)
            ZStack { Rect().preventsCapture() }.id("private")
        }"#);
        let surface = |name| query(id, &[Input::Text("surface"), Input::Text(name)]);
        let photo = surface("photo").unwrap();
        let layer = query(id, &[Input::Text("namedLayer"), Input::Text("photo")]).unwrap();
        assert_eq!(photo[..8], layer[..8]);
        assert_eq!(f64::from_le_bytes(photo[24..32].try_into().unwrap()), 30.);
        assert_eq!(f64::from_le_bytes(photo[56..64].try_into().unwrap()), 20.);
        for key in ["absent", "hidden", "private"] { assert!(surface(key).is_none(), "{key}"); }
        let names = query(id, &[Input::Text("namedParts"), Input::Text("row")]).unwrap();
        assert!(names.windows(5).any(|part| part == b"badge"));
        assert!(!names.windows(7).any(|part| part == b"private"));
        assert!(crate::free(id));
    }

    #[test]
    fn pointer_rows_leave_the_pack_local_for_the_action() {
        let id = test_page(r#"state picked = 0
VStack { for pack in [["id": 7, "files": range(500)]] key pack.id {
    Rect().frame(width: 40, height: 30).id("cell").onTap { picked = pack.id }
} }"#);
        let named = query(id, &[Input::Text("lentRow"), Input::Text("cell")]).unwrap();
        let key = i64::from_le_bytes(named[..8].try_into().unwrap());
        let read = |kind| query(id, &[Input::Text(kind), Input::Int(key)]).unwrap();
        let pointer = read("pointerRow");
        let action = read("lentRow");
        let header = 8 + 4 + 4 + 1 + 4 * 8;
        assert_eq!(pointer[..header], action[..header]);
        assert!(action.len() > pointer.len() + 500);
        assert!(action.ends_with(&pointer[header..]));
        assert!(crate::free(id));
    }

    #[test]
    fn lent_children_are_scoped_to_the_live_parent() {
        let id = test_page(r#"VStack {
            VStack { Rect().frame(height: 10).id("label") }.id("first")
            VStack { Rect().frame(height: 20).id("label") }.id("last")
        }"#);
        let named = |key| query(id, &[Input::Text("lentRow"), Input::Text(key)]).unwrap();
        let identity = |key| i64::from_le_bytes(named(key)[..8].try_into().unwrap());
        let within = |key, parent| query(id, &[Input::Text("lentRow"), Input::Text(key), Input::Int(parent)]);
        let first = identity("first");
        let last = identity("last");
        assert_eq!(within("label", first).unwrap(), named("label"));
        assert_ne!(&within("label", last).unwrap()[..8], &named("label")[..8]);
        assert_eq!(within("last", last).unwrap(), named("last"));
        assert!(within("first", last).is_none());
        assert!(within("label", -1).is_none());
        assert!(crate::free(id));
    }

    #[test]
    fn named_frames_follow_control_and_parent_availability() {
        use loom_runtime::{model::SlotId, session::Event};
        let id = test_page(r#"state locked = true
VStack { Rect().frame(width: 40, height: 30).id("row").disabled(locked) }.disabled(!locked)"#);
        let handle = find::<PageHandle>(id).unwrap();
        for dark in [false, true] {
            for locked in [false, true] {
                {
                    let mut guard = handle.lock().unwrap();
                    let live = guard.as_mut().unwrap();
                    let surface = super::super::Surface { dark, ..live.surface };
                    let change = Event::Set(SlotId(0), Input::Bool(locked));
                    super::super::perform(live, surface, &[change], &[], super::super::Output::Advance).unwrap();
                }
                let row = query(id, &[Input::Text("lentRow"), Input::Text("row")]).unwrap();
                let path = &row[53..];
                assert_eq!(path[5] & 8 != 0, locked);
                assert_eq!(path[42 + 5] & 8 != 0, !locked);
            }
        }
        assert!(crate::free(id));
    }

    #[test]
    fn an_effect_is_planned_from_names_and_rectangles() {
        use Input::{Double, Int, Null, Text};
        let id = test_page(r#"ZStack(alignment: .topLeading) {
            Rect().fill("blue").frame(width: 40, height: 20).offset(x: 100, y: 30).id("status")
            Rect().fill("blue").frame(width: 40, height: 20).hidden().id("gone")
        }.frame(width: 300, height: 200)"#);
        let handle = find::<PageHandle>(id).unwrap();
        {
            let mut guard = handle.lock().unwrap();
            let live = guard.as_mut().unwrap();
            let surface = live.surface;
            super::super::perform(live, surface, &[], &[], super::super::Output::Advance).unwrap();
        }
        assert!(crate::page_presented(id, crate::with_page_snapshot(id, |s| s.revision).unwrap()));
        let ask = |request: &[Input<'_>]| query(id, request).map(|reply| reply.as_chunks::<8>().0.iter().map(|n| f64::from_le_bytes(*n)).collect::<Vec<_>>());
        let status = ask(&[Text("rect"), Text("status"), Input::Bool(true), Null, Double(0.)]).unwrap();
        let (x, y) = (status[0], status[1]);
        let options = Input::Record(&[("size", Int(10)), ("anchor", Text("trailing")), ("inset", Int(4)), ("duration", Double(0.5))]);
        let play = |place, turned| ask(&[Text("effectPlay"), place, options, Input::Bool(turned)]);
        assert_eq!(play(Text("status"), false), Some(vec![x + 31., y + 5., 10., 10., 0.5]));
        assert_eq!(play(Text("status"), true), Some(vec![x - 1., y + 5., 10., 10., 0.5]));
        let corner = Input::List(&[Int(1), Double(2.5), Int(4), Int(4)]);
        assert_eq!(play(corner, true), Some(vec![0., -0.5, 10., 10., 0.5]));
        assert_eq!(ask(&[Text("effectFly"), corner, Text("status"), Null]), Some(vec![x, y, 40., 20., 0.2, 3., 4.5, x + 20., y + 10., 50., 2.]));
        for nowhere in [Null, Text(""), Text("missing"), Text("gone"), Input::List(&[Int(1), Int(2), Int(3)]), Input::List(&[Int(1), Int(2), Int(3), Text("x")]), Input::List(&[Int(1), Int(2), Int(3), Double(f64::NAN)])] {
            assert_eq!(play(nowhere, false), None);
            assert_eq!(ask(&[Text("effectFly"), nowhere, Text("status"), Null]), None);
            assert_eq!(ask(&[Text("effectFly"), corner, nowhere, Null]), None);
        }
        assert!(crate::free(id));
    }

    fn anchor_the_app_asks_for(source: &str, name: &str, forget: Option<Input<'static>>) -> Option<[f64; 4]> {
        use loom_runtime::{model::SlotId, session::Event};
        let id = test_page(source);
        let handle = find::<PageHandle>(id).unwrap();
        let change = |events: &[Event<'static>]| {
            let mut guard = handle.lock().unwrap();
            let live = guard.as_mut().unwrap();
            let surface = live.surface;
            super::super::perform(live, surface, events, &[], super::super::Output::Advance).unwrap();
        };
        change(&[]);
        assert!(crate::page_presented(id, crate::with_page_snapshot(id, |s| s.revision).unwrap()));
        if let Some(value) = forget { change(&[Event::Set(SlotId(0), value)]); }
        let rect = query(id, &[Input::Text("rect"), Input::Text(name), Input::Bool(false), Input::Null, Input::Double(0.)])
            .map(|rect| [0, 8, 16, 24].map(|at| f64::from_le_bytes(rect[at..at + 8].try_into().unwrap())));
        assert!(crate::free(id));
        rect
    }

    #[test]
    fn a_profile_header_shape_is_found_by_the_menu_that_changes_the_page_first() {
        let rect = anchor_the_app_asks_for(r#"state headerMenu = -1
            component Action(b) {
                ZStack(alignment: .topLeading) {
                    ZStack { Rect().frame(width: 20, height: 20) }.frame(width: 54, height: 54)
                        .glass(radius: 27, shadow: true, border: true, interactive: true, ancestorPress: true)
                        .id("peerHeader:action:" + b + ":shape")
                }.frame(width: 60, height: 80)
            }
            VStack(alignment: .leading, spacing: 0) {
                for b in ["2:more"] key b { Action(b: b).tapOnPress().id("peerHeader:action:" + b) }
                Spacer()
            }.fillWidth().fillHeight()"#, "peerHeader:action:2:more:shape", Some(Input::Int(0)));
        assert_eq!(rect.map(|r| [r[2], r[3]]), Some([54., 54.]));
    }

    #[test]
    fn a_compose_button_is_found_by_the_menu_that_forgets_it_first() {
        let rect = anchor_the_app_asks_for(r#"state menuButton = "header-control"
            VStack { Rect().frame(width: 34, height: 34).id("header-control") }"#, "header-control", Some(Input::Null));
        assert_eq!(rect.map(|r| [r[2], r[3]]), Some([34., 34.]));
    }

    #[test]
    fn a_news_more_button_is_found_by_its_menu() {
        let rect = anchor_the_app_asks_for(r#"HStack { Rect().frame(width: 32, height: 32).id("more").tapOnPress() }"#, "more", None);
        assert_eq!(rect.map(|r| [r[2], r[3]]), Some([32., 32.]));
    }

    #[test]
    fn a_gift_actions_button_is_found_by_its_menu() {
        let rect = anchor_the_app_asks_for(r#"state menuMotion = false
            ZStack { ZStack { Rect().frame(width: 30, height: 30).opacity(menuMotion ? 0 : 1).tapOnPress().id("actionsButton") } }"#, "actionsButton", None);
        assert_eq!(rect.map(|r| [r[2], r[3]]), Some([30., 30.]));
    }

    #[test]
    fn a_community_header_button_is_found_by_its_menu() {
        let rect = anchor_the_app_asks_for(r#"component Button(id) { Rect().frame(width: 36, height: 36).id(id) }
            VStack { Button(id: "header-more") }"#, "header-more", None);
        assert_eq!(rect.map(|r| [r[2], r[3]]), Some([36., 36.]));
    }

    #[test]
    fn a_click_between_a_change_and_the_next_frame_finds_the_rows_that_are_left() {
        use loom_runtime::{model::SlotId, session::Event};
        let id = test_page(r#"state rows = [1, 2, 3]
            VStack(alignment: .leading, spacing: 0) {
                for r in rows key r { Rect().frame(width: 40, height: 20).tapOnPress().id("row{r}") }
                Rect().frame(width: 40, height: 20).tapOnPress().id("tail")
                Spacer()
            }.fillWidth().fillHeight()"#);
        let handle = find::<PageHandle>(id).unwrap();
        let perform = |events: &[Event<'static>]| {
            let mut guard = handle.lock().unwrap();
            let live = guard.as_mut().unwrap();
            let surface = live.surface;
            super::super::perform(live, surface, events, &[], super::super::Output::Advance).unwrap();
        };
        let names = |y| {
            let reply = query(id, &[Input::Text("hitIDs"), Input::Double(10.), Input::Double(y)]).unwrap();
            let mut left = reply.as_slice();
            let mut names = Vec::new();
            while let Some((length, rest)) = left.split_first_chunk::<4>() {
                let (name, rest) = rest.split_at(u32::from_le_bytes(*length) as usize);
                names.push(String::from_utf8(name.to_vec()).unwrap());
                left = rest;
            }
            names
        };
        perform(&[]);
        assert_eq!(names(70.), ["tail"]);
        handle.lock().unwrap().as_mut().unwrap().page.with_session(|s| s.step(&[Event::Set(SlotId(0), Input::List(&[]))])).unwrap();
        assert!(names(70.).is_empty());
        assert_eq!(names(10.), ["tail"]);
        assert!(crate::free(id));
    }

    #[test]
    fn a_named_place_follows_a_motion_the_host_draws_with_or_without_a_fill() {
        let source = |seconds| format!(r##"state moved = 0
            state later = 0
            on move() {{ withAnimation({seconds}) {{ moved = 100 }} }}
            on follow() {{ withAnimation(60) {{ later = 100 }} }}
            VStack(alignment: .leading, spacing: 0) {{
                ZStack {{}}.frame(width: 30, height: 20).offset(x: moved, y: 0).id("bare")
                ZStack {{}}.frame(width: 30, height: 20).background("#ff0000").offset(x: moved, y: 0).id("filled")
                ZStack {{}}.frame(width: 30, height: 20).offset(x: later, y: 0).id("later")
                ZStack {{ ZStack {{}}.frame(width: 30, height: 20).id("nested") }}.offset(x: moved, y: 0)
            }}.fillWidth().fillHeight()"##);
        let turn = |name| [Input::Int(1), Input::Text(name), Input::List(&[])];
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
        for (seconds, ended) in [(60., false), (1., true)] {
            let id = super::super::motion_tests::hosted(test_page(&source(seconds)));
            let handle = find::<PageHandle>(id).unwrap();
            for call in [false, true] {
                {
                    let mut guard = handle.lock().unwrap();
                    let live = guard.as_mut().unwrap();
                    let surface = super::super::Surface { now: now - 20., ..live.surface };
                    for name in ["follow", "move"].into_iter().take(if call { 2 } else { 0 }) {
                        let turn = turn(name);
                        let event = super::super::event(Input::List(&turn), &mut std::iter::empty()).unwrap();
                        super::super::perform(live, surface, &[event], &[], super::super::Output::Advance).unwrap();
                    }
                    super::super::perform(live, surface, &[], &[], super::super::Output::Advance).unwrap();
                }
                assert!(crate::page_presented(id, crate::with_page_snapshot(id, |s| s.revision).unwrap()));
            }
            for name in ["bare", "filled", "nested", "later"] {
                let rect = query(id, &[Input::Text("rect"), Input::Text(name), Input::Bool(false), Input::Null, Input::Double(0.)]).unwrap();
                let x = f64::from_le_bytes(rect[..8].try_into().unwrap());
                assert!(if ended && name != "later" { x == 100. } else { x > 10. && x < 90. }, "{name} {ended} {x}");
            }
            assert!(crate::free(id));
        }
    }

    #[test]
    fn a_place_read_between_frames_is_not_kept_as_the_shown_one() {
        use loom_runtime::{model::SlotId, session::Event};
        let id = test_page(r#"state step = 0
            VStack(alignment: .leading, spacing: 0) {
                Rect().frame(width: 10, height: 10 + step * 10)
                Rect().frame(width: 34, height: 34).id("button")
                Spacer()
            }.fillWidth().fillHeight()"#);
        let handle = find::<PageHandle>(id).unwrap();
        let change = |events: &[Event<'static>]| {
            let mut guard = handle.lock().unwrap();
            let live = guard.as_mut().unwrap();
            let surface = live.surface;
            super::super::perform(live, surface, events, &[], super::super::Output::Advance).unwrap();
        };
        let step = |to| change(&[Event::Set(SlotId(0), Input::Int(to))]);
        let top = || query(id, &[Input::Text("rect"), Input::Text("button"), Input::Bool(false), Input::Null, Input::Double(0.)])
            .map(|rect| f64::from_le_bytes(rect[8..16].try_into().unwrap()));
        let present = || assert!(crate::page_presented(id, crate::with_page_snapshot(id, |s| s.revision).unwrap()));
        change(&[]);
        present();
        step(1);
        assert_eq!(top(), Some(20.));
        step(2);
        assert_eq!(top(), Some(30.));
        present();
        assert_eq!(top(), Some(30.));
        step(3);
        assert_eq!(top(), Some(30.));
        assert!(crate::free(id));
    }

    #[test]
    fn named_queries_follow_display_geometry_and_visibility() {
        let id = test_page(r#"ZStack {
            Rect().frame(width: 60, height: 20).id("child")
            Rect().frame(width: 10, height: 10).hidden(true).id("hidden")
        }.scale(0.5)"#);
        let handle = find::<PageHandle>(id).unwrap();
        for dark in [false, true] {
            {
                let mut guard = handle.lock().unwrap();
                let live = guard.as_mut().unwrap();
                let surface = super::super::Surface { dark, ..live.surface };
                super::super::perform(live, surface, &[], &[], super::super::Output::Advance).unwrap();
            }
            let rect = |name| query(id, &[Input::Text("rect"), Input::Text(name), Input::Bool(true)]);
            let frame = rect("child").unwrap();
            let lend = |name| query(id, &[Input::Text("lentRow"), Input::Text(name)]);
            let target = lend("child").unwrap();
            assert_eq!(&target[17..49], frame.as_slice());
            assert_eq!(target[16] & 4, 4);
            let identity = i64::from_le_bytes(target[..8].try_into().unwrap());
            let row = query(id, &[Input::Text("lentRow"), Input::Int(identity)]).expect("a scaled row is lent by its identity too");
            assert_eq!((&row[..16], &row[17..49]), (&target[..16], frame.as_slice()));
            let path = u32::from_le_bytes(target[49..53].try_into().unwrap());
            assert!(path >= 2 * 42);
            assert_eq!(f64::from_le_bytes(target[79..87].try_into().unwrap()), 60.);
            assert_eq!(f64::from_le_bytes(target[87..95].try_into().unwrap()), 20.);
            assert!(lend("unknown").is_none());
            assert_eq!(f64::from_le_bytes(frame[16..24].try_into().unwrap()), 30.);
            assert_eq!(f64::from_le_bytes(frame[24..32].try_into().unwrap()), 10.);
            assert!(rect("hidden").is_none());
            assert!(rect("absent").is_none());
            assert_eq!(query(id, &[Input::Text("namedLayer"), Input::Text("child")]).unwrap().len(), 16);
        }
        assert!(crate::free(id));
    }

    #[test]
    fn first_editor_uses_tab_order_after_a_control_even_with_equal_field_names() {
        use Input::{Bool, Int, Null, Text};
        let id = test_page(r#"state draft = ""
            VStack {
                for i in range(3) key i {
                    TextField("Field", text: $draft).frame(width: 120, height: 24).disabled(i == 1).id("same")
                    if i == 0 { Rect().frame(width: 80, height: 20).onTap { emit("pick") } }
                }
            }"#);
        let stop = |direction, from| {
            let row = query(id, &[Text("tabStop"), direction, from]).unwrap();
            i64::from_le_bytes(row[12..20].try_into().unwrap())
        };
        let first = stop(Text("editor"), Null);
        let button = stop(Bool(true), Int(first));
        let second = stop(Text("editor"), Int(button));
        assert_ne!(first, second);
        assert_eq!(stop(Bool(true), Int(button)), second);
        assert_eq!(stop(Bool(false), Int(second)), button);
        assert_eq!(stop(Bool(false), Int(button)), first);
        assert_eq!(stop(Text("editor"), Int(second)), first);
        assert!(crate::free(id));
    }

    #[test]
    fn focused_arrows_precede_shortcuts_without_following_a_replacement() {
        use crate::page::{Event, Output, SlotId, perform};
        use Input::{Bool, Int, Null, Text};
        let id = test_page(r#"state rows = [1, 2, 3]
            state choice = 0
            VStack {
                for i in rows key i {
                    Segments(titles: ["One", "Two"], binding: $choice).frame(width: 120, height: 32).disabled(i == 2).id("same")
                }
            }"#);
        let tab = |forward, from| {
            let row = query(id, &[Text("tabStop"), Bool(forward), from]).unwrap();
            i64::from_le_bytes(row[12..20].try_into().unwrap())
        };
        let route = |who, key| query(id, &[Text("focusRoute"), Int(who), Text(key)]);
        let first = tab(true, Null);
        let last = tab(true, Int(first));
        assert_ne!(first, last);
        assert_eq!(tab(false, Int(last)), first);
        assert_eq!(route(first, "right"), Some(vec![1]));
        assert_eq!(route(last, "up"), Some(vec![0]));
        let handle = find::<PageHandle>(id).unwrap();
        {
            let mut guard = handle.lock().unwrap();
            let live = guard.as_mut().unwrap();
            let mut surface = live.surface;
            surface.viewport.width += 40.;
            perform(live, surface, &[Event::Set(SlotId(0), Input::List(&[Int(4), Int(2), Int(3)]))], &[], Output::Advance).unwrap();
        }
        assert_eq!(route(first, "right"), None);
        assert_eq!(route(last, "escape"), Some(vec![1]));
        assert_ne!(tab(true, Null), first);
        assert!(crate::free(id));
    }

    #[test]
    fn repeated_tab_stops_do_not_follow_a_removed_or_disabled_occurrence() {
        use crate::page::{Event, Output, SlotId, perform};
        use Input::{Text, Bool, Int, Null};
        let id = test_page(r#"state shown = true
            state locked = false
            state draft = ""
            VStack {
                for i in range(2) key i {
                    if shown || i == 1 { TextField("Message", text: $draft).frame(width: 120, height: 28).disabled(locked).id("same") }
                    Rect().frame(width: 60, height: 8).disabled(true).onTap { emit("disabled") }
                }
            }"#);
        let tab = |forward, from| {
            let row = query(id, &[Text("tabStop"), Bool(forward), from])?;
            Some(i64::from_le_bytes(row.get(12..20)?.try_into().ok()?))
        };
        let ring = |target| query(id, &[Text("tabRing"), target]).unwrap();
        let first = tab(true, Null).unwrap();
        let second = tab(true, Int(first)).unwrap();
        assert_ne!(first, second);
        assert_eq!(tab(false, Int(second)), Some(first));
        let handle = find::<PageHandle>(id).unwrap();
        let change = |slot, value| {
            let mut guard = handle.lock().unwrap();
            let live = guard.as_mut().unwrap();
            let mut surface = live.surface;
            surface.viewport.width += 40.;
            perform(live, surface, &[Event::Set(SlotId(slot), Bool(value))], &[], Output::Advance).unwrap();
        };
        change(0, false);
        assert_eq!(ring(Int(first)), u32::MAX.to_le_bytes());
        assert_eq!(tab(true, Int(first)), None);
        assert_eq!(tab(true, Null), Some(second));
        change(1, true);
        assert_eq!(ring(Int(second)), u32::MAX.to_le_bytes());
        assert_eq!(tab(false, Null), None);
        assert!(crate::free(id));
    }

    #[test]
    fn a_lost_tab_ring_keeps_its_place_until_focus_or_a_click_moves_it() {
        use crate::page::{Event, Output, SlotId, perform};
        use loom_runtime::controls::{Point, actions::Tap, batch::{Input as Control, TimedInput}};
        use Input::{Bool, Double, Int, Null, Text};
        for event in [None, Some(Control::Focus(None)), Some(Control::ClickPress { point: Point { x: 1., y: 1. }, clicks: 1 })] {
            let id = test_page(r#"state shown = true
                VStack {
                    Rect().frame(width: 80, height: 24).onTap {}.id("first")
                    if shown { Rect().frame(width: 80, height: 24).onTap {}.id("middle") }
                    Rect().frame(width: 80, height: 24).onTap {}.id("next")
                    Rect().frame(width: 80, height: 24).onTap {}.id("last")
                }"#);
            let handle = find::<PageHandle>(id).unwrap();
            let show = |shown| {
                let mut guard = handle.lock().unwrap();
                let live = guard.as_mut().unwrap();
                perform(live, live.surface, &[Event::Set(SlotId(0), Bool(shown))], &[], Output::Advance).unwrap();
            };
            let tab = |forward, from| {
                let row = query(id, &[Text("tabStop"), Bool(forward), from]).unwrap();
                i64::from_le_bytes(row[12..20].try_into().unwrap())
            };
            let ring = |target| query(id, &[Text("tabRing"), Int(target), Null, Double(0.)]).unwrap();
            let first = tab(true, Null);
            let middle = tab(true, Int(first));
            let next = tab(true, Int(middle));
            let last = tab(false, Null);
            assert_ne!(ring(middle), u32::MAX.to_le_bytes());
            show(false);
            assert_eq!(ring(middle), u32::MAX.to_le_bytes());
            assert_eq!(tab(true, Null), next);
            assert_eq!(tab(false, Null), first);
            if let Some(event) = event {
                let mut guard = handle.lock().unwrap();
                let live = guard.as_mut().unwrap();
                let inputs = [TimedInput { time: live.surface.now, event }];
                live.page.step_inputs(&[], &inputs, live.surface, &mut live.metrics, |_, _, _| Tap::default()).unwrap();
            }
            show(true);
            let returned = tab(true, Int(first));
            assert_ne!(returned, middle);
            assert_eq!(tab(false, Null), if event.is_some() { last } else { returned });
            assert_eq!(tab(true, Null), if event.is_some() { first } else { next });
            assert!(crate::free(id));
        }
    }

    #[test]
    fn tab_queries_follow_the_swift_focus_recording_until_activation() {
        use crate::page::{Event, Output, Size, SlotId, Surface, perform};

        let recording = include_str!("../../../runtime/tests/fixtures/focus-keys.txt");
        let (document, cases) = recording.split_once("\ncase ").unwrap();
        let mut checked = 0;
        for case in cases.split("\ncase ") {
            let (name, steps) = case.split_once('\n').unwrap();
            let id = host::tests::hosted(document.trim_end(), 0);
            let handle = find::<PageHandle>(id).unwrap();
            let viewport = Size { width: 400., height: 400. };
            let mut surface = Surface { viewport, reduces_motion: true, ..Surface::default() };
            let advance = |surface, events: &[Event<'_>]| {
                let mut guard = handle.lock().unwrap();
                perform(guard.as_mut().unwrap(), surface, events, &[], Output::Advance).unwrap();
            };
            advance(surface, &[]);
            let mut from = Input::Null;
            for line in steps.lines() {
                let (step, expected) = line.split_once(" | ").unwrap();
                surface.now += 1.;
                let mut stop = None;
                match step.split(' ').collect::<Vec<_>>()[..] {
                    ["key", "space" | "return" | "enter"] => break,
                    ["key", key @ ("tab" | "shift+tab")] => {
                        let reply = query(id, &[Input::Text("tabStop"), Input::Bool(key == "tab"), from]).unwrap();
                        assert_eq!(reply.len(), 20, "{name}: {step}");
                        let word = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().unwrap());
                        let (node, key) = (word(&reply[4..8]), word(&reply[..4]));
                        let guard = handle.lock().unwrap();
                        let page = &guard.as_ref().unwrap().page;
                        let at = word(&reply[8..12]);
                        assert_eq!(resolve(page, node.into(), key.into()), Some(at), "{name}: {step}");
                        stop = Some(at);
                        from = Input::Int(i64::from_le_bytes(reply[12..20].try_into().unwrap()));
                    }
                    ["width", width] => {
                        surface.viewport.width = width.parse().unwrap();
                        advance(surface, &[]);
                    }
                    ["set", slot, value] => {
                        let index = {
                            let guard = handle.lock().unwrap();
                            let session = guard.as_ref().unwrap().page.snapshot().unwrap().session;
                            session.document().slots.iter().position(|s| session.values().string(s.name) == Ok(slot)).unwrap()
                        };
                        let value = value.parse().map_or_else(|_| Input::Bool(value.parse().unwrap()), Input::Int);
                        advance(surface, &[Event::Set(SlotId(index as u32), value)]);
                    }
                    _ => panic!("{step}"),
                }
                let mut actual = "- | -".to_owned();
                if let Input::Int(_) = from {
                    let reply = query(id, &[Input::Text("tabRing"), from]).unwrap();
                    let at = u32::from_le_bytes(reply[..4].try_into().unwrap());
                    if let Some(stop) = stop { assert_eq!(stop, at, "{name}: {step}"); }
                    if at == u32::MAX {
                        from = Input::Null;
                    } else {
                        assert_eq!(reply.len(), 44, "{name}: {step}");
                        let guard = handle.lock().unwrap();
                        let shown = guard.as_ref().unwrap().page.snapshot().unwrap();
                        let target = shown.layout.id(shown.session, shown.layout.element(at as usize).unwrap());
                        let side = |bytes: &[u8]| format!("{:?}", f64::from_le_bytes(bytes.try_into().unwrap()));
                        let frame = reply[4..36].chunks_exact(8).map(side).collect::<Vec<_>>().join(" ");
                        actual = format!("{target} | {frame}");
                    }
                }
                assert_eq!(actual, expected.strip_suffix(" | -").unwrap(), "{name}: {step}");
                checked += 1;
            }
            assert!(crate::free(id));
        }
        assert_eq!(checked, 151);
    }

    #[test]
    fn a_tab_stop_on_another_page_loses_the_focus_ring() {
        let id = test_page(r#"state p = 1
Pager(selection: $p) {
    VStack { Rect().frame(width: 80, height: 40).onTap {}.id("first") }
    VStack { Rect().frame(width: 80, height: 40).onTap {}.id("second") }
}"#);
        let handle = find::<PageHandle>(id).unwrap();
        for (name, visible) in [("first", false), ("second", true)] {
            let (at, identity) = {
                let guard = handle.lock().unwrap();
                let page = &guard.as_ref().unwrap().page;
                let at = page.named_instance(name).unwrap();
                (at, page.snapshot().unwrap().session.instances()[at as usize].identity.0)
            };
            let reply = query(id, &[Input::Text("tabRing"), Input::Int(identity as i64)]).unwrap();
            assert_eq!(u32::from_le_bytes(reply[..4].try_into().unwrap()), if visible { at } else { u32::MAX });
        }
        assert!(crate::free(id));
    }

    #[test]
    fn only_the_selected_fitting_alternative_requests_more_rows() {
        for (width, expected) in [(1, "wide"), (10000, "narrow")] {
            let id = test_page(&format!(r#"ViewThatFits {{
    ScrollView {{ Rect().frame(height: 20) }}.frame(width: {width}).loadMore(id: "wide")
    ScrollView {{ Rect().frame(height: 20) }}.loadMore(id: "narrow")
}}"#));
            let handle = find::<PageHandle>(id).unwrap();
            let mut guard = handle.lock().unwrap();
            let page = &mut guard.as_mut().unwrap().page;
            assert_eq!(page.host_load_more().unwrap(), [expected]);
            assert!(page.host_load_more().unwrap().is_empty());
            assert!(crate::free(id));
        }
    }

    #[test]
    fn the_tab_ring_follows_the_drawn_frame_of_a_moved_view() {
        let id = test_page(r#"Rect().frame(width: 80, height: 40).onTap {}.offset(x: 30, y: 50).id("moved")"#);
        let handle = find::<PageHandle>(id).unwrap();
        let (identity, frame) = {
            let mut guard = handle.lock().unwrap();
            let page = &mut guard.as_mut().unwrap().page;
            let at = page.named_instance("moved").unwrap();
            let frame = page.inspected_frame(at).unwrap();
            (page.snapshot().unwrap().session.instances()[at as usize].identity.0, frame)
        };
        let reply = query(id, &[Input::Text("tabRing"), Input::Int(identity as i64)]).unwrap();
        let shown: Vec<f64> = reply[4..36].chunks_exact(8).map(|bytes| f64::from_le_bytes(bytes.try_into().unwrap())).collect();
        assert_eq!(shown, [frame.x - 3., frame.y - 3., frame.width + 6., frame.height + 6.]);
        assert!(crate::free(id));
    }

    #[test]
    fn keyboard_scroll_follows_the_selected_page_even_when_the_other_list_is_measured() {
        let id = test_page(r#"state p = 1
Pager(selection: $p) {
    ScrollView { Rect().frame(height: 2000) }.id("first")
    ZStack { ScrollView { Rect().frame(height: 2000) }.id("second") }
}"#);
        let handle = find::<PageHandle>(id).unwrap();
        {
            let mut guard = handle.lock().unwrap();
            let page = &mut guard.as_mut().unwrap().page;
            let selected = page.named_instance("second");
            assert!(selected.is_some());
            assert_eq!(page.wheel_hit(None, false, false, None).unwrap(), selected);
            assert_eq!(page.wheel_hit(None, true, false, None).unwrap(), None);
        }
        assert!(crate::free(id));
    }

    #[test]
    fn dragging_back_to_the_selected_page_does_not_start_a_release_slide() {
        let doc = super::super::motion_tests::test_document(r#"state selected = 0
Pager(selection: $selected) { Rect(); Rect() }.id("pager")"#);
        let id = super::super::host::tests::hosted_document(&doc, 0);
        let handle = find::<PageHandle>(id).unwrap();
        let instance = handle.lock().unwrap().as_ref().unwrap().page.named_instance("pager").unwrap();
        let step = |scrolls: &[loom_runtime::page::Scroll]| {
            let mut guard = handle.lock().unwrap();
            let live = guard.as_mut().unwrap();
            super::super::perform(live, live.surface, &[], scrolls, super::super::Output::Advance).unwrap();
            let snapshot = live.page.snapshot().unwrap();
            let x = snapshot.layout.layout.tree.offset(snapshot.layout.element(instance as usize).unwrap()).x;
            drop(guard);
            let state = query(id, &[Input::Text("pagerState"), Input::Int(instance.into())]).unwrap();
            let kept = i32::from_le_bytes(state[8..12].try_into().unwrap()) - 1;
            let slide = state.get(12..20).map(|bytes| f64::from_le_bytes(bytes.try_into().unwrap()));
            (x, kept, slide)
        };
        let drag = loom_runtime::page::Scroll { instance, distance: 120. };
        assert_eq!(step(&[drag]), (120., 1, None));
        assert_eq!(query(id, &[Input::Text("restPager"), Input::Int(instance.into())]), Some(vec![1]));
        assert_eq!(step(&[]), (0., -1, None));
        assert_eq!(step(&[drag]), (120., 1, None));
        assert_eq!(step(&[loom_runtime::page::Scroll { instance, distance: -120. }]), (120., 1, Some(120.)));
        assert!(crate::free(id));
    }

    #[test]
    fn hosted_pager_defers_the_neighbour_until_the_first_drag_step() {
        let doc = super::super::motion_tests::test_document(r#"state selected = 0
Pager(selection: $selected) {
    Rect().id("first")
    ZStack { ScrollView { Rect().frame(height: 800) }.id("inner") }.id("next")
    Rect().id("last")
}.id("pager")"#);
        let id = super::super::host::tests::hosted_document(&doc, 0);
        let handle = find::<PageHandle>(id).unwrap();
        let height = || {
            let mut guard = handle.lock().unwrap();
            let page = &mut guard.as_mut().unwrap().page;
            let at = page.named_instance("inner").unwrap();
            let snapshot = page.snapshot().unwrap();
            snapshot.layout.layout.tree.content(snapshot.layout.element(at as usize).unwrap()).height
        };
        assert_eq!(height(), 0.);
        let instance = handle.lock().unwrap().as_ref().unwrap().page.named_instance("pager").unwrap();
        let selection = || {
            let bytes = query(id, &[Input::Text("pagerLayout"), Input::Int(instance.into())]).unwrap();
            let index = |at: usize| i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) - 1;
            (index(9), index(13))
        };
        assert_eq!(selection(), (0, -1));
        let keep = |index| query(id, &[Input::Text("keepPage"), Input::Int(instance.into()), Input::Int(index)]);
        assert!(keep(3).is_none());
        assert!(keep(-2).is_none());
        assert_eq!(keep(1), Some(vec![1]));
        let step = |distance| {
            let mut guard = handle.lock().unwrap();
            let live = guard.as_mut().unwrap();
            let scroll = loom_runtime::page::Scroll { instance, distance };
            super::super::perform(live, live.surface, &[], if distance == 0. { &[] } else { std::slice::from_ref(&scroll) }, super::super::Output::Advance).unwrap();
            let snapshot = live.page.snapshot().unwrap();
            let e = snapshot.layout.element(instance as usize).unwrap();
            let tree = &snapshot.layout.layout.tree;
            (tree.offset(e).x, tree.scroll(e).unwrap().pager_keep)
        };
        assert_eq!(step(0.), (0., 1));
        assert_eq!(selection(), (0, 1));
        assert_eq!(height(), 800.);
        assert_eq!(step(90.), (90., 1));
        assert!(crate::free(id));
    }

    #[test]
    fn opening_frames_require_the_editor_to_be_outside_the_virtual_rows() {
        let id = test_page(r#"state query = ""
ScrollView { List { for i in range(100) key i { SearchField("Name", text: $query).frame(height: 32) }.rowHeight(32) } }"#);
        assert!(query(id, &[Input::Text("openingFrames")]).is_none());
        assert!(crate::free(id));
    }

    #[test]
    fn host_frames_keep_scroll_geometry_realized_row_indices_and_following_siblings() {
        let id = test_page("VStack { ScrollView { List { for i in range(200) key i { Rect().frame(height: 30) } } }.frame(height: 90)\nRect().frame(width: 20, height: 10) }");
        let elements = query(id, &[Input::Text("elements"), Input::Null]).unwrap();
        let revision = i64::from_le_bytes(elements[16..24].try_into().unwrap());
        let current = query(id, &[Input::Text("elements"), Input::Int(revision)]).unwrap();
        for kind in ["hostFrames", "placedFrames"] {
            let stamped = query(id, &[Input::Text(kind), Input::Text("revision")]).unwrap();
            assert_eq!(&stamped[..24], current.as_slice());
            assert_eq!(stamped[24..], query(id, &[Input::Text(kind)]).unwrap());
        }
        let bytes = query(id, &[Input::Text("hostFrames")]).unwrap();
        let mut frame = bytes.as_slice();
        let mut scrolls = 0;
        let mut lists = 0;
        while !frame.is_empty() {
            let flags = frame[5];
            if frame.len() == 42 {
                assert_eq!(frame[4], 17);
                assert_eq!(f64::from_le_bytes(frame[34..42].try_into().unwrap()), 10.);
            }
            frame = &frame[42..];
            if flags & 4 != 0 {
                scrolls += 1;
                assert!(f64::from_le_bytes(frame[8..16].try_into().unwrap()) > 90.);
                frame = &frame[40..];
            }
            if flags & 8 != 0 {
                lists += 1;
                let number = |offset: usize| u32::from_le_bytes(frame[offset..offset + 4].try_into().unwrap());
                assert_eq!(number(0), 0);
                assert_eq!(number(4), 3);
                assert_eq!(number(8), u32::MAX);
                let count = number(20) as usize;
                assert!((3..200).contains(&count));
                for row in 0..count {
                    assert_eq!(number(24 + row * 4), row as u32);
                }
                frame = &frame[24 + count * 4..];
            }
        }
        assert_eq!((scrolls, lists), (1, 1));
        assert!(crate::free(id));
    }

    #[test]
    fn opening_frames_leave_out_lazy_rows_and_keep_following_siblings() {
        let id = test_page("VStack { ScrollView { List { for i in range(200) key i { Rect().frame(height: 30) } } }.frame(height: 90)\nRect().frame(width: 20, height: 10) }");
        let frames = query(id, &[Input::Text("openingFrames")]).unwrap();
        let records = frames.chunks_exact(42);
        assert!(records.remainder().is_empty());
        let kinds = records.map(|row| row[4]).collect::<Vec<_>>();
        assert_eq!(kinds, [0, 12, 13, 16, 17]);
        let tail = &frames[frames.len() - 16..];
        assert_eq!(f64::from_le_bytes(tail[..8].try_into().unwrap()), 20.0);
        assert_eq!(f64::from_le_bytes(tail[8..].try_into().unwrap()), 10.0);
        assert!(crate::free(id));
    }
}

#[test]
fn resting_pointer_uses_the_presented_row_without_opening_another() {
    use super::{Output, motion_tests, request_scroll, step, with_page_snapshot};
    use loom_runtime::layout::request::{Aim, ScrollRequest};
    let id = motion_tests::test_page(r#"ScrollView {
        List(spacing: 0) {
            for i in range(10000) key i {
                Rect().frame(height: 30).fillWidth().tooltip(str(i)).hoverColor(.red).cursor("pointingHand")
            }
        }
    }.fillWidth().fillHeight().id("feed")"#);
    let read = |y| query(id, &[Input::Text("pointer"), Input::Int(40), Input::Int(y), Input::Bool(true)]).unwrap();
    let visible = || with_page_snapshot(id, |s| {
        let mounted = s.session.instances().iter().map(|i| i.identity.0).collect::<Vec<_>>();
        (s.revision, mounted, s.session.evaluations(), s.session.row_updates())
    }).unwrap();
    let mut last = None;
    for row in [0, 1, 19, 801, 9021] {
        if row != 0 {
            request_scroll(id, ScrollRequest { id: "feed".into(), aim: Aim::Offset(30. * row as f64), animated: false, duration: None }, None, true).unwrap();
            assert_eq!(step(id, Some(&motion_tests::packet(None, None)), Output::Advance).state, crate::DONE);
        }
        let before = visible();
        assert!(before.1.len() < 200);
        let answer = read(45);
        let identity = u64::from_le_bytes(answer[5..13].try_into().unwrap());
        assert_ne!(last, Some(identity));
        last = Some(identity);
        assert!(before.1.contains(&identity));
        assert_eq!(&answer[5..13], &answer[21..29]);
        assert_eq!(&answer[33..], (row + 1).to_string().as_bytes());
        assert_eq!(u32::from_le_bytes(answer[1..5].try_into().unwrap()), loom_runtime::controls::hover::cursor_kind("pointingHand"));
        assert_eq!(read(45), answer);
        assert_eq!(&read(-1)[5..29], &[255; 24]);
        assert_eq!(visible(), before);
    }
    assert!(crate::free(id));
}

#[test]
fn a_press_keeps_the_next_row_from_lighting_or_showing_a_tip() {
    use super::motion_tests;
    let id = motion_tests::test_page(r#"VStack(spacing: 0) {
        Rect().frame(height: 60).fillWidth().hoverColor(.red).tooltip("new")
        Rect().fillHeight().fillWidth().onTap {}
    }.fillWidth().fillHeight()"#);
    let look = || query(id, &[Input::Text("pointer"), Input::Int(30), Input::Int(20), Input::Bool(false)]).unwrap();
    assert_eq!(&look()[33..], b"new");
    motion_tests::touch(id, 0.1, true);
    let answer = look();
    assert_eq!(answer[0], 0);
    assert_eq!(&answer[5..29], &[255; 24]);
    assert!(answer[33..].is_empty());
    motion_tests::touch(id, 0.2, false);
    assert_eq!(&look()[33..], b"new");
    assert!(crate::free(id));
}

#[test]
fn cursor_uses_text_before_button_and_host_cursor_targets() {
    let id = super::motion_tests::test_page(r#"state hits = 0
Rect().frame(width: 80, height: 40).onTap { hits += 1 }"#);
    let hit = |buttons, hidden, action, link, selectable| {
        query(id, &[Input::Text("cursor"), Input::Int(202), Input::Int(680),
            Input::Bool(buttons), Input::Bool(hidden), action, Input::Bool(link),
            Input::Bool(false), Input::Bool(selectable)]).map(|v| v[4..].to_vec())
    };
    assert!(hit(false, false, Input::Null, false, false).is_none());
    assert_eq!(hit(true, false, Input::Null, false, false).unwrap(), b"pointingHand");
    assert_eq!(hit(true, false, Input::Null, false, true).unwrap(), b"iBeam");
    assert_eq!(hit(true, false, Input::Text("iBeam"), true, true).unwrap(), b"iBeam");
    assert_eq!(hit(true, true, Input::Text("iBeam"), false, true).unwrap(), b"pointingHand");
    assert!(crate::free(id));
}

#[test]
fn text_target_lends_the_hit_label_with_its_padding_and_identity() {
    let document = super::motion_tests::test_document(r#"VStack {
        for item in ["Alpha", "Beta"] key item {
            Text(item).selectable().padding(4).frame(width: 120, height: 32).id(item)
        }
    }"#);
    let hex: String = document.iter().map(|byte| format!("{byte:02x}")).collect();
    let id = host::tests::hosted(&hex, 1);
    let mut ids = Vec::new();
    for name in ["Alpha", "Beta"] {
        let frame = query(id, &[Input::Text("rect"), Input::Text(name), Input::Bool(true)]).unwrap();
        let origin = |at| f64::from_le_bytes(frame[at..at+8].try_into().unwrap()) as i64;
        let hit = query(id, &[Input::Text("textTarget"), Input::Int(origin(0) + 20), Input::Int(origin(8) + 14)]).unwrap();
        assert_eq!(f64::from_le_bytes(hit[0..8].try_into().unwrap()), 16.);
        assert_eq!(f64::from_le_bytes(hit[8..16].try_into().unwrap()), 10.);
        let identity = i64::from_le_bytes(hit[16..24].try_into().unwrap());
        let kept = query(id, &[Input::Text("textTarget"), Input::Int(identity)]).unwrap();
        assert_eq!(&hit[16..], kept.as_slice());
        assert!(kept.windows(name.len()).any(|part| part == name.as_bytes()));
        ids.push(identity);
    }
    assert_ne!(ids[0], ids[1]);
    assert!(query(id, &[Input::Text("textTarget"), Input::Int(-1)]).is_none());
    assert!(crate::free(id));
}

#[test]
fn text_leaf_respects_the_requested_node_and_current_display_name() {
    let document = super::motion_tests::test_document(r#"VStack { Text("alpha").id("first"); Text("beta") }"#);
    let hex: String = document.iter().map(|byte| format!("{byte:02x}")).collect();
    let id = host::tests::hosted(&hex, 1);
    let (first, next) = {
        let handle = find::<PageHandle>(id).unwrap();
        let guard = handle.try_lock().unwrap();
        let snapshot = guard.as_ref().unwrap().page.snapshot().unwrap();
        let mut text = snapshot.session.instances().iter().filter(|i| i.kind == Kind::Text as u8);
        (i64::from(text.next().unwrap().node.0), i64::from(text.next().unwrap().node.0))
    };
    let read = |node, name| query(id, &[Input::Text("textLeaf"), Input::Int(node), Input::Text(name), Input::Int(-1)]);
    assert!(read(first, "first").unwrap().windows(5).any(|s| s == b"alpha"));
    assert!(read(next, "").unwrap().windows(4).any(|s| s == b"beta"));
    assert!(read(next, "first").is_none());
    assert!(read(first, "missing").is_none());
    assert!(crate::free(id));
}

pub(super) struct RowMeasure<'a>(pub(super) &'a mut super::Hosted);

impl super::TextHost for RowMeasure<'_> {
    fn text(&mut self, _: super::TextItem<'_>, _: f64) -> super::TextAnswer {
        super::TextAnswer { size: super::Size::default(), reusable: false }
    }

    fn image(&mut self, _: &str) -> super::Size { super::Size::default() }

    fn page_text_uses_session(&self) -> bool { true }

    fn page_text(&mut self, item: super::TextItem<'_>, width: f64, session: &super::Session<'_>, _: &[super::EvaluatedProperty], _: loom_runtime::model::Value, line_breaks: Option<bool>) -> super::TextAnswer {
        self.0.text(&item, width, session, line_breaks).unwrap_or_else(|| self.text(item, width))
    }
}

fn list_at(session: &super::Session<'_>, node: u32) -> Option<usize> {
    let mut lists = session.instances().iter().enumerate().filter(|(_, i)| i.node.0 == node && session.lazy_rows(i.identity).is_some());
    let (at, _) = lists.next()?;
    lists.next().is_none().then_some(at)
}

fn is_transparent(session: &super::Session<'_>, props: &[loom_runtime::session::EvaluatedProperty]) -> bool {
    props
        .iter()
        .rev()
        .find(|p| p.key == 22 && p.action.is_none())
        .is_some_and(|p| session.values().double(p.value).is_some_and(|v| v <= 0.))
}

pub(super) fn write_row_target(snapshot: &loom_runtime::page::Snapshot<'_, '_>, node: u32, row: u32, w: &mut Writer) -> Option<()> {
    let (scroll, target) = row_target(snapshot, node, row)?;
    w.u32(scroll)?;
    w.byte(0)?;
    w.floats(&[target])
}

pub(super) fn row_target(snapshot: &loom_runtime::page::Snapshot<'_, '_>, node: u32, row: u32) -> Option<(u32, f64)> {
    let (mut at, id, _) = search_list(snapshot, node)?;
    loop {
        let item = snapshot.session.instances().get(at as usize)?;
        if item.kind == loom_runtime::layout::tree::Kind::Scroll as u8 {
            let scroll = snapshot.layout.element(at as usize)?;
            let (list, origin, rows) = snapshot.layout.pin_rows(scroll)?;
            if list != id { return None; }
            let height = snapshot.layout.layout.tree.n(scroll).frame.height;
            return Some((at, origin + rows.offsets.get(row as usize)? - height / 2.));
        }
        at = item.parent?;
    }
}

pub(super) fn search_list(snapshot: &loom_runtime::page::Snapshot<'_, '_>, node: u32) -> Option<(u32, super::InstanceId, f64)> {
    let session = snapshot.session;
    let at = list_at(session, node)?;
    let item = &session.instances()[at];
    use loom_runtime::layout::{tree::Kind, style::flag};
    if session.trust() != super::Trust::App || session.instances().get(item.parent? as usize)?.kind != Kind::List as u8 {
        return None;
    }
    let mut ancestor = Some(at as u32);
    while let Some(i) = ancestor {
        let source = session.instances().get(i as usize)?;
        let element = snapshot.layout.element(i as usize)?;
        let tree = &snapshot.layout.layout.tree;
        let inactive = !tree.n(element).kind.transparent()
            && tree.host(element).is_some_and(|pe| tree.n(pe).kind == Kind::Fits && tree.chosen(pe) != element);
        if inactive || tree.is_pager(element) || !tree.is_live(element) || tree.style(element).has(flag::HIDDEN)
            || is_transparent(session, source.properties.slice(session.properties())?) {
            return None;
        }
        ancestor = source.parent;
    }
    let parent = snapshot.layout.element(item.parent? as usize)?;
    let width = snapshot.layout.layout.tree.n(parent).frame.width - snapshot.layout.insets(parent).horizontal();
    (width.is_finite() && width > 0.).then_some((at.try_into().ok()?, item.identity, width))
}

#[test]
fn keyed_motion_follows_a_hold_during_a_fling_then_rejects_the_old_layer() {
    use super::{Event, SlotId, Output};
    let page = super::motion_tests::test_page(include_str!("../../../../Tests/Fixtures/row-owners.loom"));
    let handle = find::<PageHandle>(page).unwrap();
    let show = |start: i64| {
        let mut guard = handle.lock().unwrap();
        let live = guard.as_mut().unwrap();
        let values: Vec<_> = (start..100).map(Input::Int).collect();
        let surface = super::Surface { viewport: super::Size { width: 200., height: 90. }, ..live.surface };
        super::perform(live, surface, &[Event::Set(SlotId(0), Input::List(&values))], &[], Output::Advance).unwrap();
        let revision = live.page.snapshot().unwrap().revision;
        live.present(revision, true).unwrap();
        live.page.named_instance("right").unwrap()
    };
    let mut previous: Option<[Input; 3]> = None;
    let read = |bytes: &[u8], at| u64::from_le_bytes(bytes[at..at+8].try_into().unwrap());
    for start in [0, -2, -6] {
        let scroll = show(start);
        let by = Input::Double(12.);
        let pos = Input::Int(scroll.into());
        let key = Input::Int(1);
        let scope = Input::Text("right");
        let count = || super::with_page_snapshot(page, |s| (s.revision, s.session.instances().len())).unwrap();
        let before = count();
        let motion = query(page, &[Input::Text("motionRow"), scope, key, Input::Text("m1"), pos, by, Input::Text("target")]).unwrap();
        assert_eq!(read(&motion, 0), before.0);
        assert_eq!(&motion[52..56], &[0; 4]);
        assert_eq!(motion.len(), 70);
        let frames = query(page, &[Input::Text("motionRow"), scope, key, Input::Text("m1"), pos, by, Input::Text("frames")]).unwrap();
        assert_eq!(frames[..4], 1u32.to_le_bytes());
        assert_eq!(frames[8..12], *b"part");
        let token = [Input::Int(page as i64), Input::Int(before.0 as i64), Input::Int(read(&motion, 8) as i64)];
        let layer = query(page, &[Input::Text("namedLayer"), Input::List(&token)]).unwrap();
        assert_eq!(layer[..8], motion[8..16]);
        let child = query(page, &[Input::Text("motionRow"), scope, key, Input::Text("part"), pos, by]).unwrap();
        let x = f64::from_bits(read(&child, 40)) + 3.;
        let y = f64::from_bits(read(&child, 48)) + 3.;
        assert!(x >= 100.);
        assert_eq!(y, 31.);
        assert_eq!(f64::from_bits(read(&motion, 28)), y - 3.);
        let point = [Input::Double(x), Input::Double(y)];
        let press = |point| query(page, &[Input::Text("motionRow"), scope, key, Input::Text("m1"), pos, by, Input::List(point)]);
        let target = press(&point).unwrap();
        assert_eq!(target[8..16], child[..8]);
        assert_eq!(target[20..52], child[8..40]);
        assert_eq!(target[52..56], [0; 4]);
        assert!(press(&[Input::Double(x - 100.), point[1]]).is_none());
        let hit = query(page, &[Input::Text("renderedRows"), scope, pos, by, Input::Double(x), Input::Double(y)]).unwrap();
        assert_eq!(read(&hit, 9), 1);
        assert_eq!(read(&hit, 25), read(&child, 16));
        let visible = query(page, &[Input::Text("renderedRows"), scope, pos, by, Input::Int(0), Input::Int(0), Input::Int(200), Input::Int(90), Input::Int(28)]).unwrap();
        assert_eq!(visible.len(), 2 * 49);
        let mut guard = handle.lock().unwrap();
        let live = guard.as_mut().unwrap();
        assert_eq!(live.page.wheel_hit(Some(Point { x, y }), false, false, slide(pos, by).unwrap()).unwrap(), Some(scroll));
        if let Some(stale) = previous {
            let mut reason = Reason::Invalid;
            assert!(answer(page, live, &[Input::Text("namedLayer"), Input::List(&stale)], &mut reason).is_none());
            assert!(matches!(reason, Reason::Stale));
        }
        previous = Some(token);
        drop(guard);
        super::state_tests::hold(page, pos, Some((1, 40., false)));
        assert_eq!(before, count());
    }
    show(30);
    assert!(query(page, &[Input::Text("motionRow"), Input::Text("right"), Input::Int(1), Input::Text("m1"), Input::Null, Input::Int(0), Input::Text("target")]).is_none());
    assert!(query(page, &[Input::Text("namedLayer"), Input::List(&previous.unwrap())]).is_none());
    assert!(crate::free(page));
}

#[test]
fn scoped_rows_follow_the_presented_list_and_refuse_recycled_handles() {
    let id = super::motion_tests::test_page(r#"
        HStack(spacing: 0) {
            ScrollView { List(spacing: 0) { for i in range(100) key i {
                VStack { Rect().frame(width: 24, height: 40).id("part") }
            } } }.frame(width: 100, height: 90).id("left")
            ScrollView { List(spacing: 0) { for i in range(100) key i {
                VStack { Rect().frame(width: 24, height: 40).id("part") }
            } } }.frame(width: 100, height: 90).id("right")
        }
    "#);
    let window = || super::with_page_snapshot(id, |s| {
        let lists = s.session.instances().iter().filter_map(|i| {
            let (_, window) = s.session.lazy_rows(i.identity)?;
            Some((i.identity.0, window))
        }).collect::<Vec<_>>();
        (s.revision, s.session.instances().len(), lists)
    }).unwrap();
    let before = window();
    assert_eq!(before.2.len(), 2);
    assert!(super::page_presented(id, before.0));
    let list = |n: usize| [Input::Int(id as i64), Input::Int(before.0 as i64), Input::Int(before.2[n].0 as i64)];
    let (left, right) = (list(0), list(1));
    let handle = find::<PageHandle>(id).unwrap();
    let scroll = handle.lock().unwrap().as_ref().unwrap().page.named_instance("right").unwrap();
    let part = |scope, distance| query(id, &[Input::Text("motionRow"), scope, Input::Int(0), Input::Text("part"), Input::Int(scroll.into()), Input::Double(distance)]);
    let x = |bytes: &[u8], at| f64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    let a = part(Input::List(&left), 12.).unwrap();
    let b = part(Input::List(&right), 12.).unwrap();
    assert_eq!(a.len(), 72);
    assert_ne!(a[..8], b[..8]);
    assert_eq!(x(&b, 8) - x(&a, 8), 100.);
    assert_eq!(x(&b, 16) - x(&a, 16), -12.);
    assert_eq!((x(&a, 64), x(&b, 64)), (40., 28.));
    assert!(part(Input::Null, 0.).is_none());
    let index = query(id, &[Input::Text("rowIndex"), Input::List(&right), Input::Int(99), Input::Null]).unwrap();
    assert_eq!(index, 99_u32.to_le_bytes());
    let rows = |extra: &[Input<'_>]| query(id, &[&[Input::Text("renderedRows"), Input::List(&right), Input::Int(scroll.into()), Input::Double(12.)][..], extra].concat()).unwrap();
    let point = [Input::Double(x(&b, 40) + 3.), Input::Double(x(&b, 48) + 4.)];
    let hit = rows(&point);
    assert_eq!(hit.len(), 49);
    assert_eq!(x(&hit, 25), x(&b, 16));
    let visible = |top| rows(&[Input::Int(0), Input::Int(0), Input::Int(1000), Input::Int(1000), Input::Int(top)]);
    assert_eq!(visible(0).len(), 3 * 49);
    assert_eq!(visible(28).len(), 2 * 49);
    assert!(rows(&[Input::Double(x(&a, 40) + 3.), point[1]]).is_empty());
    assert_eq!(before, window());
    let mut stale = right;
    stale[1] = Input::Int(before.0 as i64 - 1);
    let mut reason = Reason::Invalid;
    let mut guard = handle.lock().unwrap();
    assert!(answer(id, guard.as_mut().unwrap(), &[Input::Text("motionRow"), Input::List(&stale), Input::Int(0), Input::Text("part"), Input::Null, Input::Double(0.)], &mut reason).is_none());
    assert!(matches!(reason, Reason::Stale));
    drop(guard);
    assert!(crate::free(id));
}

#[test]
fn a_row_under_the_top_inset_is_found_at_a_point_but_is_not_listed_as_seen() {
    let id = super::motion_tests::test_page(r#"
        ZStack(alignment: .topLeading) {
            ScrollView { List(spacing: 0) { for i in range(100) key i {
                Rect().frame(width: 100, height: 20)
            } } }.frame(width: 100, height: 120).contentInsets(top: 30, bottom: 20).id("rows")
        }.fillWidth().fillHeight()
    "#);
    assert!(super::page_presented(id, super::with_page_snapshot(id, |s| s.revision).unwrap()));
    let scroll = find::<PageHandle>(id).unwrap().lock().unwrap().as_ref().unwrap().page.named_instance("rows").unwrap();
    let rows = |extra: &[Input<'_>]| query(id, &[&[Input::Text("renderedRows"), Input::Text("rows"), Input::Int(scroll.into()), Input::Double(25.)][..], extra].concat()).unwrap();
    let keys = |rows: Vec<u8>| rows.chunks(49).map(|row| (i64::from_le_bytes(row[9..17].try_into().unwrap()), f64::from_le_bytes(row[25..33].try_into().unwrap()))).collect::<Vec<_>>();
    let at = |y| keys(rows(&[Input::Double(10.), Input::Double(y)]));
    assert_eq!(keys(rows(&[Input::Int(0), Input::Int(0), Input::Int(100), Input::Int(120), Input::Int(0)])), [(1, 25.), (2, 45.), (3, 65.), (4, 85.)]);
    assert_eq!(at(50.), [(2, 45.)]);
    assert_eq!(at(102.), []);
    assert_eq!(at(110.), []);
    assert_eq!(at(27.), [(1, 25.)]);
    assert_eq!(at(10.), [(0, 5.)]);
    assert!(crate::free(id));
}

#[test]
fn scroll_flight_keeps_an_action_until_the_host_grabs_the_same_list() {
    use super::{Output, motion_tests, request_scroll, step, with_page_snapshot};
    use loom_runtime::layout::request::{Aim, ScrollRequest};
    let id = motion_tests::test_page(r#"ScrollView { Rect().frame(width: 420, height: 2400) }.id("feed")"#);
    let owner = with_page_snapshot(id, |s| s.session.instances()[0].identity.0).unwrap();
    let read = || with_page_snapshot(id, |s| s.layout.scroll_goal(s.layout.element(0).unwrap())).unwrap();
    let interrupt = |keyed| query(id, &[Input::Text("scrollFlight"), Input::Int(owner as i64), Input::Bool(keyed)]);
    assert!(read().is_none());
    request_scroll(id, ScrollRequest { id: "feed".into(), aim: Aim::Offset(360.), animated: true, duration: None }, None, true).unwrap();
    assert_eq!(step(id, Some(&motion_tests::packet(None, None)), Output::Advance).state, crate::DONE);
    assert_eq!(read(), Some(360.));
    assert!(interrupt(true).is_some());
    assert_eq!(read(), Some(360.));
    assert!(interrupt(false).is_some());
    assert!(read().is_none());
    assert!(crate::free(id));
}

#[test]
fn scroll_offsets_agree_before_and_after_the_host_knows_the_instance() {
    use super::{Output, motion_tests, step, with_page_snapshot};
    let id = motion_tests::test_page("ScrollView { Rect().frame(width: 420, height: 2400) }");
    let (node, scroll, child) = with_page_snapshot(id, |s| {
        let items = s.session.instances();
        (items[0].node.0, items[0].identity.0, items[1].identity.0)
    }).unwrap();
    let path = [Input::Int(node.into()), Input::Int(0), Input::Null];
    let read = |owner| query(id, &[Input::Text("scrollOffsets"), owner]);
    assert_eq!(read(Input::List(&path)).unwrap(), [0; 16]);
    assert_eq!(step(id, Some(&motion_tests::packet(None, Some(0))), Output::Advance).state, crate::DONE);
    let shown = read(Input::List(&path)).unwrap();
    assert_eq!(shown, [0_f64.to_le_bytes(), 23_f64.to_le_bytes()].concat());
    assert_eq!(read(Input::Int(scroll as i64)), Some(shown));
    assert!(read(Input::Int(child as i64)).is_none());
    assert!(crate::free(id));
}

#[test]
fn keyboard_row_uses_the_key_and_preserves_the_previous_height() {
    let id = super::motion_tests::test_page(r#"
        HStack {
            ScrollView { List(spacing: 0) { for k in ["a", "b", "c", "d"] key k {
                Rect().frame(width: 100, height: 70).id(k)
            } } }.frame(width: 100, height: 100).id("other")
            ScrollView { List(spacing: 0) { for k in ["a", "b", "c", "d"] key k {
                Rect().frame(width: 100, height: 80).id(k)
            } } }.frame(width: 100, height: 100).id("chats")
        }
    "#);
    let (rev, node, identity) = super::with_page_snapshot(id, |s| {
        let root = &s.session.instances()[0];
        (s.revision, root.node.0, root.identity.0)
    }).unwrap();
    assert!(super::page_presented(id, rev));
    let reveal = |scope, key, direction| query(id, &[Input::Text("keyboardRow"), Input::Text(scope), Input::Text(key), Input::Int(7), direction, Input::Text("a")]);
    let offset = |key, direction| reveal("chats", key, direction);
    let y = |bytes: Vec<u8>| f64::from_le_bytes(bytes.try_into().unwrap());
    assert_eq!(y(reveal("other", "b", Input::Null).unwrap()), 40.);
    assert!(reveal("absent", "b", Input::Null).is_none());
    assert_eq!(y(offset("a", Input::Null).unwrap()), -7.);
    assert_eq!(y(offset("b", Input::Null).unwrap()), 60.);
    assert_eq!(y(offset("b", Input::Int(1)).unwrap()), -7.);
    assert_eq!(y(offset("b", Input::Int(-1)).unwrap()), 140.);
    assert!(offset("gone", Input::Null).is_none());
    let root = [Input::Int(node.into()), Input::Int(0), Input::Null];
    let answer = query(id, &[Input::Text("rowHandles"), Input::List(&[Input::List(&root)])]).unwrap();
    assert_eq!(answer.len(), 12);
    assert_eq!(answer[..8], identity.to_le_bytes());
    assert_eq!(answer[8..], 0u32.to_le_bytes());
    assert!(crate::free(id));
}

#[cfg(test)]
fn raised_page(source: &str) -> (u64, Vec<i64>) {
    let id = super::motion_tests::test_page(source);
    let identities = super::with_page_snapshot(id, |s| s.session.instances().iter().map(|i| i.identity.0 as i64).collect::<Vec<_>>()).unwrap();
    (id, identities)
}

#[cfg(test)]
fn called(id: u64, name: &str) -> i64 {
    let bytes = query(id, &[Input::Text("lentRow"), Input::Text(name)]).unwrap();
    i64::from_le_bytes(bytes[..8].try_into().unwrap())
}

#[cfg(test)]
#[derive(Clone, Copy, Default)]
struct Press<'a> {
    scroll: Option<i64>,
    part: Option<i64>,
    shaped: &'a [Input<'a>],
    missed: &'a [Input<'a>],
}

#[cfg(test)]
fn press(id: u64, x: f64, y: f64, press: Press<'_>) -> Vec<u8> {
    let optional = |value: Option<i64>| value.map_or(Input::Null, Input::Int);
    query(id, &[Input::Text("foreground"), Input::Double(x), Input::Double(y), optional(press.scroll), optional(press.part),
        Input::List(press.shaped), Input::List(press.missed)]).unwrap()
}

#[cfg(test)]
type Planes = (Vec<(i64, Vec<i64>)>, Vec<(i64, i64)>, Vec<i64>);

#[cfg(test)]
fn planes(id: u64, host: i64, media: &[i64], views: &[i64]) -> Planes {
    let list = |ids: &[i64]| ids.iter().map(|&id| Input::Int(id)).collect::<Vec<_>>();
    let (media, views) = (list(media), list(views));
    let bytes = query(id, &[Input::Text("hostedPlanes"), Input::Int(host), Input::List(&media), Input::List(&views)]).unwrap();
    let mut at = 0;
    let mut take = |size: usize| {
        let mut value = [0; 8];
        value[..size].copy_from_slice(&bytes[at..at + size]);
        at += size;
        i64::from_le_bytes(value)
    };
    let scrolls = (0..take(4)).map(|_| {
        let scroll = take(8);
        (scroll, (0..take(4)).map(|_| take(8)).collect())
    }).collect();
    let parts = (0..take(4)).map(|_| (take(8), take(8))).collect();
    let unraised = (0..take(4)).map(|_| take(8)).collect();
    (scrolls, parts, unraised)
}

#[test]
fn a_press_is_the_raised_views_where_they_are_painted() {
    let (id, _) = raised_page(r##"
        ZStack(alignment: .topLeading) {
            ZStack(alignment: .topLeading) {
                Rect().fill("#ff0000").frame(width: 40, height: 40).margin(leading: 180).aboveNatives().id("outside")
                Rect().fill("#00ff00").frame(width: 40, height: 40).hitThrough().aboveNatives()
            }.frame(width: 100, height: 100).clip()
            Rect().fill("#0000ff").frame(width: 40, height: 40).offset(x: 30, y: 140).aboveNatives().id("moved")
            ZStack { Spacer() }.frame(width: 40, height: 40).margin(leading: 200, top: 100).aboveNatives().onLongPress { emit("long") }
            ZStack { Spacer() }.frame(width: 40, height: 40).margin(leading: 250, top: 100).aboveNatives()
            Rect().fill("#000000").frame(width: 40, height: 40).margin(leading: 120)
        }.frame(width: 300, height: 200)
    "##);
    let root = |x, y| press(id, x, y, Press::default());
    assert_eq!(root(190., 10.), [0], "clipped by its parent");
    assert_eq!(root(10., 10.), [0], "lets the pointer through");
    assert_eq!(root(50., 150.), [1], "where the offset draws it");
    assert_eq!(root(220., 120.), [1], "a raised container with a gesture is painted");
    assert_eq!(root(270., 120.), [0], "a bare one is not");
    assert_eq!(root(130., 10.), [0], "painted but not raised");
    let (moved, other) = (called(id, "moved"), called(id, "outside"));
    assert_eq!(press(id, 50., 150., Press { missed: &[Input::Int(moved)], ..Press::default() }), [0], "its host layer declines the point");
    let shaped = [Input::Int(other), Input::Int(moved)];
    let asked = press(id, 50., 150., Press { shaped: &shaped, ..Press::default() });
    assert_eq!((asked[0], &asked[1..]), (2, &moved.to_le_bytes()[..]), "the page names the slot whose shape decides");
    assert_eq!(press(id, 50., 150., Press { shaped: &shaped[..1], ..Press::default() }), [1], "once asked, it is not named again");
    assert_eq!(press(id, 220., 120., Press { shaped: &shaped, ..Press::default() }), [1], "another view decides without any shape");
    assert!(crate::free(id));
}

#[test]
fn raised_content_over_a_part_is_what_is_drawn_above_it() {
    let (id, _) = raised_page(r##"
        ZStack(alignment: .topLeading) {
            Rect().fill("#ff0000").frame(width: 100, height: 100).aboveNatives()
            ZStack(alignment: .topLeading) { Media("inside").frame(width: 100, height: 100) }.aboveNatives().id("part")
            Rect().fill("#0000ff").frame(width: 40, height: 40).aboveNatives()
        }.frame(width: 300, height: 200)
    "##);
    let part = Some(called(id, "part"));
    assert_eq!(press(id, 20., 20., Press { part, ..Press::default() }), [1], "drawn above the part");
    assert_eq!(press(id, 80., 80., Press { part, ..Press::default() }), [0], "only the part and what lies under it");
    assert_eq!(press(id, 80., 80., Press::default()), [1]);
    let ids = super::with_page_snapshot(id, |s| s.session.instances().iter().map(|i| i.identity.0 as i64).collect::<Vec<_>>()).unwrap();
    let above = [Input::Int(1), Input::Int(part.unwrap())];
    assert_eq!(query(id, &[Input::Text("raiseInScrolls"), Input::List(&above), Input::List(&[])]).unwrap(), [1]);
    let drawn = super::with_page_snapshot(id, |s| s.layout.raised_in_scrolls().iter().map(|&(view, plane)| (view.0 as i64, plane)).collect::<Vec<_>>()).unwrap();
    assert_eq!(drawn, [(*ids.last().unwrap(), 0)], "what is raised at the root and drawn after the part shares its plane");
    assert!(crate::free(id));
}

#[test]
fn a_host_hears_which_part_each_of_its_views_is_in_and_which_scroll_view_raises_over_it() {
    let (id, _) = raised_page(r##"
        ZStack(alignment: .topLeading) {
            ZStack { Media("inside").frame(width: 40, height: 40) }.margin(top: 100).aboveNatives().id("panel")
            ScrollView {
                ZStack(alignment: .topLeading) {
                    Media("moving").frame(width: 100, height: 40)
                    Rect().fill("#ff0000").frame(width: 100, height: 40).aboveNatives().id("heading")
                }
            }.frame(width: 300, height: 100).id("scroll")
        }.frame(width: 300, height: 200)
    "##);
    let media = |name| super::with_page_snapshot(id, |s| {
        let session = s.session;
        session.instances().iter().find(|item| item.properties.slice(session.properties()).unwrap().iter()
            .any(|p| p.key == 29 && session.values().text(p.value).is_ok_and(|text| text == name))).unwrap().identity.0 as i64
    }).unwrap();
    let (moving, inside) = (media("moving"), media("inside"));
    let (scroll, panel, heading) = (called(id, "scroll"), called(id, "panel"), called(id, "heading"));
    let (scrolls, parts, unraised) = planes(id, 1 | 4, &[moving, inside], &[moving, inside]);
    assert_eq!(scrolls, [(scroll, vec![moving])], "the media view moves with its scroll view");
    assert_eq!(parts, [(inside, panel)]);
    assert!(unraised.is_empty(), "its heading is raised over the media view");
    assert_eq!(press(id, 10., 10., Press { scroll: Some(scroll), ..Press::default() }), [1]);
    assert_eq!(press(id, 10., 10., Press::default()), [0], "it moves with the scroll view, not with the root");
    assert_eq!(press(id, 10., 150., Press { scroll: Some(scroll), ..Press::default() }), [0], "outside the scroll view");
    let (scrolls, ..) = planes(id, 1 | 8, &[], &[inside]);
    assert_eq!(scrolls, [(scroll, vec![inside])], "a view drawn behind the raising scroll view goes under its content");
    let (scrolls, parts, unraised) = planes(id, 0, &[moving], &[moving, inside]);
    assert!(scrolls.is_empty(), "a host that raises nothing in scroll views");
    assert_eq!(parts, [(inside, panel)]);
    assert_eq!(unraised, [heading], "its heading then stays where it is");
    let over = |planes: &[Input<'_>]| query(id, &[Input::Text("raiseInScrolls"), Input::List(planes), Input::List(&[])]).unwrap();
    planes(id, 1 | 4, &[moving], &[moving]);
    assert_eq!(over(&[Input::Int(0), Input::Int(scroll)]), [1]);
    assert_eq!(over(&[Input::Int(0), Input::Int(scroll)]), [0], "nothing changed");
    assert_eq!(over(&[]), [1]);
    assert!(crate::free(id));
}

#[cfg(test)]
const PHOTO_PAGE: &str = r##"state faded = false
    state late = false
    ScrollView {
        ZStack(alignment: .topLeading) {
            Rect().fill("#111111").frame(width: 40, height: 18).id("behind")
            ZStack(alignment: .topLeading) {
                ZStack(alignment: .topLeading) {
                    Media("photo").frame(width: 200, height: 120)
                    Rect().fill("#222222").frame(width: 40, height: 18).offset(x: 0, y: 40)
                }
                Rect().fill("#333333").frame(width: 40, height: 18).offset(x: 0, y: 70)
            }.opacity(faded ? 0.5 : 1)
            Rect().fill("#444444").frame(width: 40, height: 18).offset(x: 150, y: 90)
            Rect().fill("#555555").frame(width: 40, height: 18).offset(x: 221, y: 0)
            if late { ZStack { Media("late").frame(width: 20, height: 20) }.margin(leading: 100, top: 40) }
        }
    }.frame(width: 400, height: 300).id("scroll")"##;

#[cfg(test)]
fn over_photo(source: &str, host: i64) -> impl Fn(f64, f64) -> u8 + use<> {
    let (id, _) = raised_page(source);
    let scroll = called(id, "scroll");
    let media = super::with_page_snapshot(id, |s| s.session.instances().iter().filter(|i| i.kind == Kind::Media as u8).map(|i| i.identity.0 as i64).collect::<Vec<_>>()).unwrap();
    planes(id, host, &media, &media);
    move |x, y| press(id, x, y, Press { scroll: Some(scroll), ..Press::default() })[0]
}

#[test]
fn what_is_drawn_after_media_and_over_it_stays_over_it_while_the_media_scrolls() {
    let over = over_photo(PHOTO_PAGE, 4);
    assert_eq!(over(160., 95.), 0, "the host does not keep content over its media");
    let over = over_photo(PHOTO_PAGE, 2 | 4);
    assert_eq!(over(160., 95.), 1, "a sibling after the media that covers it");
    assert_eq!(over(5., 45.), 1, "beside it, inside the same frame");
    assert_eq!(over(5., 75.), 1, "after the frame around it");
    assert_eq!(over(225., 5.), 0, "beside the media");
    assert_eq!(over(5., 5.), 0, "drawn before the media");
    let over = over_photo(&PHOTO_PAGE.replace("state faded = false", "state faded = true"), 2 | 4);
    assert_eq!((over(5., 45.), over(5., 75.), over(160., 95.)), (0, 0, 1), "a faded ancestor keeps its content, not what follows it");
    let over = over_photo(&PHOTO_PAGE.replace("state late = false", "state late = true"), 2 | 4);
    assert_eq!((over(5., 45.), over(160., 95.)), (0, 0), "content drawn before a later media stays under it");
}

#[test]
fn a_row_outside_a_lazy_list_moves_by_the_path_of_its_loop() {
    let id = super::motion_tests::test_page(r#"
        HStack(spacing: 0) {
            for tab in ["a", "b", "c"] key tab { Rect().frame(width: 20, height: 20) }.onMove { emit("move", from, to) }
        }
    "#);
    let nodes = super::with_page_snapshot(id, |s| s.session.instances()[..2].iter().map(|i| i64::from(i.node.0)).collect::<Vec<_>>()).unwrap();
    let step = |at: usize| [Input::Int(nodes[at]), Input::Int(0), Input::Null];
    let path = [step(0), step(1)].concat();
    let order = || super::with_page_snapshot(id, |s| s.session.display_order(s.session.instances()[1].identity).map(<[u32]>::to_vec)).unwrap();
    let moves = |list, from| query(id, &[Input::Text("moveDisplayRow"), Input::List(list), Input::Int(from), Input::Int(2)]);
    assert_eq!(order(), None);
    assert_eq!(moves(&path, 0), Some(vec![1]));
    assert_eq!(order(), Some(vec![1, 2, 0]));
    assert_eq!(moves(&path, 3), None);
    assert_eq!(moves(&step(0), 0), None);
    assert_eq!(order(), Some(vec![1, 2, 0]));
    assert!(crate::free(id));
}

#[test]
fn mixed_row_keys_resolve_without_moving_the_list_window() {
    let id = super::motion_tests::test_page(r#"
        ScrollView {
            List {
                for row in ["service-123", "service-124"] + range(200) key row {
                    Rect().frame(height: 40)
                }
            }
        }.frame(width: 300, height: 120)
    "#);
    let window = || super::with_page_snapshot(id, |s| {
        let list = s.session.instances().iter().find(|i| s.session.lazy_rows(i.identity).is_some()).unwrap();
        (Input::Int(list.node.0.into()), s.session.lazy_rows(list.identity).unwrap().1)
    }).unwrap();
    let (node, before) = window();
    assert!(!before.contains(&179));
    let index = |key, hint| {
        let bytes = query(id, &[Input::Text("rowIndex"), node, key, hint])?;
        Some(u32::from_le_bytes(bytes.try_into().unwrap()))
    };
    assert_eq!(index(Input::Text("service-124"), Input::Null), Some(1));
    assert_eq!(index(Input::Int(0), Input::Null), Some(2));
    assert_eq!(index(Input::Int(177), Input::Int(177)), Some(179));
    assert_eq!(index(Input::Text("177"), Input::Int(179)), None);
    assert_eq!(window().1, before);
    assert!(crate::free(id));
}

#[test]
fn holding_a_key_inside_an_underestimated_row_measures_it_first() {
    let id = super::motion_tests::test_page(include_str!("../../../../Tests/Fixtures/held-underestimated.loom"));
    let handle = find::<PageHandle>(id).unwrap();
    let scroll = {
        let mut guard = handle.lock().unwrap();
        let snapshot = guard.as_mut().unwrap().page.snapshot().unwrap();
        Input::Int(snapshot.session.instances().iter().position(|i| i.kind == 12).unwrap() as i64)
    };
    super::state_tests::hold(id, scroll, Some((50, -456., false)));
    {
        let mut guard = handle.lock().unwrap();
        let live = guard.as_mut().unwrap();
        super::perform(live, live.surface, &[], &[], super::Output::Advance).unwrap();
    }
    let shown = query(id, &[Input::Text("heldRow"), scroll, Input::Double(0.)]).unwrap();
    assert_eq!(i64::from_le_bytes(shown[9..].try_into().unwrap()), 50);
    assert_eq!(f64::from_le_bytes(shown[..8].try_into().unwrap()), -456.);
    assert!(crate::free(id));
}

#[test]
fn holding_a_key_keeps_the_same_row_in_the_window_across_insertions() {
    use super::{Event, SlotId, Output};
    let id = super::motion_tests::test_page("state rows = []\nScrollView { List(spacing: 0) { for i in rows key i { Rect().frame(height: 40) } } }.frame(width: 200, height: 150)");
    let handle = find::<PageHandle>(id).unwrap();
    let show = |items: std::ops::Range<i64>, height| {
        let mut guard = handle.lock().unwrap();
        let live = guard.as_mut().unwrap();
        let values: Vec<_> = items.map(Input::Int).collect();
        let surface = super::Surface { viewport: super::Size {width: 200., height}, ..live.surface };
        super::perform(live, surface, &[Event::Set(SlotId(0), Input::List(&values))], &[], Output::Advance).unwrap();
    };
    show(0..100, 150.);
    let scroll = {
        let mut guard = handle.lock().unwrap();
        let snapshot = guard.as_mut().unwrap().page.snapshot().unwrap();
        let at = snapshot.session.instances().iter().position(|i| i.kind == 12).unwrap();
        Input::Int(at as i64)
    };
    let held = || query(id,&[Input::Text("heldRow"),scroll,Input::Double(0.)]).unwrap();
    let first = held();
    for (slide, key, y) in [(18., 0, -18.), (39.5, 1, 0.5), (48., 1, -8.), (80., 2, 0.)] {
        let shown = query(id, &[Input::Text("heldRow"), scroll, Input::Double(slide)]).unwrap();
        assert_eq!(i64::from_le_bytes(shown[9..].try_into().unwrap()), key);
        assert_eq!(f64::from_le_bytes(shown[..8].try_into().unwrap()), y);
    }
    super::state_tests::hold(id, scroll, Some((67, 8., false)));
    show(-5..100, 150.);
    let row = held();
    assert_ne!(first,row);
    assert_eq!(f64::from_le_bytes(row[..8].try_into().unwrap()),8.);
    assert_eq!(i64::from_le_bytes(row[9..].try_into().unwrap()), 67);
    show(-12..100, 150.);
    assert_eq!(held(),row);
    show(-12..100, 1360.);
    let bottom = held();
    assert_eq!(f64::from_le_bytes(bottom[..8].try_into().unwrap()), 0.);
    assert_eq!(i64::from_le_bytes(bottom[9..].try_into().unwrap()), 66);
    super::state_tests::hold(id, scroll, Some((67, -130., false)));
    show(-12..100, 150.);
    super::state_tests::hold(id, scroll, None);
    let clipped = held();
    assert_eq!(i64::from_le_bytes(clipped[9..].try_into().unwrap()), 70);
    assert_eq!(f64::from_le_bytes(clipped[..8].try_into().unwrap()), -10.);
    super::state_tests::hold(id, Input::Null, Some((30, 4., true)));
    show(0..100, 150.);
    let restored = query(id, &[Input::Text("heldRow"), Input::Int(-1), Input::Double(0.)]).unwrap();
    assert_eq!(i64::from_le_bytes(restored[9..].try_into().unwrap()), 29);
    assert_eq!(f64::from_le_bytes(restored[..8].try_into().unwrap()), -36.);
    let rows = query(id, &[Input::Text("renderedRows")]).unwrap();
    let target = rows.chunks_exact(49).find(|entry| i64::from_le_bytes(entry[9..17].try_into().unwrap()) == 30).unwrap();
    assert_eq!(f64::from_le_bytes(target[25..33].try_into().unwrap()), 4.);
    assert!(crate::free(id));
}

#[test]
fn measure_honors_both_limits_without_replacing_placed_frames() {
    let document = super::motion_tests::test_document(r#"Rect().fillWidth().fillHeight().id("box")"#);
    let hex: String = document.iter().map(|byte| format!("{byte:02x}")).collect();
    let id = host::tests::hosted(&hex, 1);
    let frame = || query(id, &[Input::Text("frame"), Input::Text("box")]).unwrap();
    let before = frame();
    let measure = |height| query(id, &[Input::Text("measure"), Input::Double(91.5), height]);
    let answer = measure(Input::Int(43)).unwrap();
    assert_eq!(answer, [91.5_f64.to_le_bytes(), 43_f64.to_le_bytes()].concat());
    assert!(measure(Input::Null).is_none());
    assert!(measure(Input::Double(f64::NAN)).is_none());
    assert!(measure(Input::Int(-2)).is_none());
    assert_eq!(measure(Input::Int(-1)), query(id, &[Input::Text("measure"), Input::Double(91.5)]));
    assert_eq!(frame(), before);
    assert!(crate::free(id));
}

#[test]
fn context_menu_handles_segments_empty_space_and_natural_measure() {
    let document = super::motion_tests::test_document(r#"state picked = -1
VStack(spacing: 0) {
    Segments(titles: ["One", "Two", "Three"], selected: 0).frame(width: 240, height: 34).onMenu { picked = segment }.id("s")
    Rect().frame(width: 240, height: 40)
    Text("hello")
}"#);
    let hex: String = document.iter().map(|byte| format!("{byte:02x}")).collect();
    let id = host::tests::hosted(&hex, 1);
    let choice = query(id, &[Input::Text("segmentSelection"), Input::Text("s")]).unwrap();
    assert_eq!(&choice[..5], &[1, 0, 0, 0, 0]);
    assert_eq!(choice.len(), 37);
    let interaction = query(id, &[Input::Text("segmentInteraction"), Input::Text("s")]).unwrap();
    assert_eq!(interaction, [0; 18]);
    let slots = query(id, &[Input::Text("segmentSlots"), Input::Text("s")]).unwrap();
    let f64_at = |b: &[u8], i: usize| f64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    let (fx, fy) = (f64_at(&slots, 0), f64_at(&slots, 8));
    let count = u32::from_le_bytes(slots[32..36].try_into().unwrap()) as usize;
    assert_eq!(count, 3);
    for expected in 0..3usize {
        let off = 36 + expected * 32;
        let sx = f64_at(&slots, off) + f64_at(&slots, off + 16) / 2.;
        let hit = query(id, &[Input::Text("contextMenu"), Input::Double(fx + sx), Input::Double(fy + 17.), Input::Bool(true)]).unwrap();
        assert_eq!(hit[0], 2);
        assert_eq!(i64::from_le_bytes(hit[61..69].try_into().unwrap()), expected as i64);
    }
    let miss = query(id, &[Input::Text("contextMenu"), Input::Double(fx + 20.), Input::Double(fy + 50.), Input::Bool(true)]).unwrap();
    assert_eq!(miss, [0]);
    let text_fb = query(id, &[Input::Text("contextMenu"), Input::Double(fx + 120.), Input::Double(fy + 80.), Input::Bool(true)]).unwrap();
    assert_eq!(text_fb, [1]);
    let text_no_menu = query(id, &[Input::Text("contextMenu"), Input::Double(fx + 120.), Input::Double(fy + 80.), Input::Bool(false)]).unwrap();
    assert_eq!(text_no_menu, [0]);
    let measured = query(id, &[Input::Text("measure"), Input::Double(-1.)]).unwrap();
    assert_eq!(measured.len(), 16);
    assert!(f64_at(&measured, 0) >= 240. && f64_at(&measured, 8) >= 74.);
    assert!(crate::free(id));
}

#[test]
fn horizontal_swipe_and_pager_swipe_back_answer_from_rust() {
    let hex_of = |src: &str| {
        let doc = super::motion_tests::test_document(src);
        doc.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let id = host::tests::hosted(&hex_of(r##"VStack(spacing: 0) {
        Segments(titles: ["Alpha One", "Beta Two", "Gamma Three", "Delta Four", "Epsilon Five"], selected: 0).frame(width: 140, height: 34).id("s")
        ScrollView(.horizontal) { HStack(spacing: 0) { Rect().frame(width: 400, height: 40) } }.frame(width: 140, height: 40)
        Rect().frame(width: 140, height: 40).reveal(trailing: [["id": "del", "title": "Del", "color": "#ff0000"]]) { }
        Rect().frame(width: 140, height: 40)
    }"##), 1);
    let f64_at = |b: &[u8], i: usize| f64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    let slots = query(id, &[Input::Text("segmentSlots"), Input::Text("s")]).unwrap();
    let (fx, fy) = (f64_at(&slots, 0), f64_at(&slots, 8));
    let strip = query(id, &[Input::Text("horizontalSwipe"), Input::Double(fx + 70.), Input::Double(fy + 17.)]).unwrap();
    assert_eq!(strip, [1]);
    let hscroll = query(id, &[Input::Text("horizontalSwipe"), Input::Double(fx + 70.), Input::Double(fy + 54.)]).unwrap();
    assert_eq!(hscroll, [1]);
    let reveal = query(id, &[Input::Text("horizontalSwipe"), Input::Double(fx + 130.), Input::Double(fy + 94.)]).unwrap();
    assert_eq!(reveal[0], 2);
    assert!(f64_at(&reveal, 1) > 0. && f64_at(&reveal, 9) == 140.);
    let plain = query(id, &[Input::Text("horizontalSwipe"), Input::Double(fx + 70.), Input::Double(fy + 134.)]).unwrap();
    assert_eq!(plain, [0]);
    assert!(crate::free(id));
    for (page_index, expected) in [(0, 0u8), (1, 1u8)] {
        let src = format!("state p = {page_index}\nPager(selection: $p) {{ Text(\"a\") Text(\"b\") }}");
        let id = host::tests::hosted(&hex_of(&src), 1);
        assert_eq!(query(id, &[Input::Text("pagerBlocksSwipeBack")]).unwrap(), [expected]);
        let hit = |x| query(id, &[Input::Text("hitPager"), Input::Double(x), Input::Double(1.)]);
        assert!(hit(1.).is_some());
        assert!(hit(-1.).is_none());
        assert!(crate::free(id));
    }
}

#[test]
fn pager_wheel_keeps_the_horizontal_axis_outside_the_container() {
    let doc = super::motion_tests::test_document(r#"
        state p = 0
        Pager(selection: $p) { Text("first") Text("second") }
    "#);
    let id = host::tests::hosted_document(&doc, 1);
    let wheel = |x, dy, owner, locked| query(id, &[
        Input::Text("wheelTargets"), Input::Int(x), Input::Int(1), Input::Int(-5), Input::Int(dy),
        owner, Input::Bool(locked), Input::Bool(true),
    ]).unwrap();
    let first = wheel(1, 0, Input::Null, false);
    assert_eq!(first.len(), 50);
    assert_eq!(first[25], 3);
    let owner = i64::from_le_bytes(first[26..34].try_into().unwrap());
    assert_ne!(owner, -1);
    assert_eq!(&first[34..42], &owner.to_le_bytes());
    assert_eq!(f64::from_le_bytes(first[42..50].try_into().unwrap()), 5.);
    let next = wheel(-20, -20, Input::Int(owner), true);
    assert_eq!(&next[25..], &first[25..]);
    assert_eq!(wheel(-20, -20, Input::Null, false).len(), 25);
    assert!(crate::free(id));
}

#[test]
fn a_page_tells_what_a_wheel_and_a_finger_scroll_at_a_point() {
    const WHEEL: u8 = 1;
    const TOUCH: u8 = 2;
    const NO: u8 = 4;
    let tall = |around: &str| format!("ScrollView {{ {around} Rect().frame(width: 90, height: 400) }}");
    let strip = |policy: &str| format!("ScrollView(.horizontal) {{ Rect().frame(width: 400, height: 60) }}{policy}");
    let slider = |policy: &str| tall(&format!("Slider(value: $v){policy}.frame(width: 90, height: 60)"));
    for (source, expected) in [
        ("Rect()".into(), 0),
        ("ScrollView { Rect().frame(width: 90, height: 20) }".into(), 0),
        (tall(""), WHEEL | TOUCH),
        (strip(""), WHEEL | TOUCH),
        (strip(".stripWheel()"), TOUCH),
        (strip(r#".stripWheel("pass")"#), WHEEL | TOUCH),
        ("Pager(selection: $p) { Rect() Rect() }".into(), TOUCH),
        ("Pager(selection: $p) { Rect() Rect() }.disabled(true)".into(), 0),
        (tall("") + ".busy(true)", 0),
        (tall("") + ".swallowsScroll()", WHEEL | TOUCH | NO),
        (tall("Rect().frame(width: 90, height: 60).swallowsScroll()"), WHEEL | TOUCH | NO),
        (slider(".vertical()"), WHEEL | TOUCH | NO),
        (slider(".vertical().disabled(true)"), WHEEL | TOUCH),
        (slider(""), WHEEL | TOUCH),
    ] as [(String, u8); 14] {
        let source = format!("state p = 0\nstate v = 0.5\nZStack {{ {source}.frame(width: 100, height: 60).id(\"box\") }}");
        let id = host::tests::hosted_document(&super::motion_tests::test_document(&source), 1);
        let frame = query(id, &[Input::Text("rect"), Input::Text("box"), Input::Bool(true)]).unwrap();
        let number = |at: usize| f64::from_le_bytes(frame[at..at + 8].try_into().unwrap());
        assert_eq!([number(16), number(24)], [100., 60.], "{source}");
        let found = query(id, &[Input::Text("scrollsAt"), Input::Double(number(0) + 50.), Input::Double(number(8) + 30.)]);
        assert_eq!(found.as_deref(), Some(&[expected][..]), "{source}");
        assert!(crate::free(id));
    }
}

#[test]
fn a_page_words_what_a_hosted_view_says_about_its_parts() {
    let id = host::tests::hosted_document(&super::motion_tests::test_document("Rect()"), 1);
    let part = |role, label, value| [role, Input::Int(15), Input::Bool(false), Input::Bool(true), Input::Int(1 << 5 | 1 << 9), Input::Text(label), value];
    let (mute, name, row) = (
        part(Input::Text("checkBox"), "Mute", Input::Int(1)),
        part(Input::Text("staticText"), "Name", Input::Text("Ann")),
        part(Input::Null, "", Input::Null),
    );
    let told = query(id, &[Input::Text("hostedAccess"), Input::List(&[Input::List(&mute), Input::List(&name), Input::List(&row)])]).unwrap();
    let mut expected = Vec::new();
    for (role, on, label) in [(2u32, 2u8, "Mute"), (4, 0, "Name, Ann"), (15, 0, "")] {
        expected.extend(role.to_le_bytes());
        expected.extend((1u32 << 5).to_le_bytes());
        expected.push(on);
        expected.extend((label.len() as u32).to_le_bytes());
        expected.extend(label.as_bytes());
        expected.extend(0u32.to_le_bytes());
    }
    assert_eq!(told, expected);
    let short = &mute[..6];
    assert!(query(id, &[Input::Text("hostedAccess"), Input::List(&[Input::List(short)])]).is_none());
    assert!(crate::free(id));
}

#[test]
fn a_page_says_loading_and_done_to_a_host_that_asks() {
    let id = host::tests::hosted_document(&super::motion_tests::test_document("state waiting = true\nRect().busy(waiting).onTap { waiting = false }"), 1);
    let ask = |time, is_covered| query(id, &[Input::Text("speech"), Input::Int(1), Input::Int(time), Input::Bool(is_covered)]).unwrap();
    let said = |lines: &[&str], next: Option<f64>| {
        let mut reply = b"LPA1".to_vec();
        reply.extend((lines.len() as u32).to_le_bytes());
        for line in lines {
            reply.extend(u32::MAX.to_le_bytes());
            reply.extend((line.len() as u32).to_le_bytes());
            reply.extend(line.as_bytes());
        }
        reply.push(next.is_some().into());
        reply.extend(next.into_iter().flat_map(f64::to_le_bytes));
        reply
    };
    assert_eq!(ask(1, false), said(&[], Some(1.25)));
    assert_eq!(ask(2, false), said(&["Loading"], None));
    assert!(crate::free(id));
}

#[test]
fn text_target_stops_at_the_named_control_in_front_of_the_label() {
    let document = super::motion_tests::test_document(r#"
        meta textInteractionOccluder = "cover"
        ZStack(alignment: .topLeading) {
            Text("[Select outside](route)").markdown().selectable().frame(width: 120, height: 32).id("label")
            Rect().frame(width: 40, height: 32).id("cover")
        }
    "#);
    let id = host::tests::hosted_document(&document, 1);
    let frame = query(id, &[Input::Text("rect"), Input::Text("label"), Input::Bool(true)]).unwrap();
    let origin = |at| f64::from_le_bytes(frame[at..at + 8].try_into().unwrap()) as i64;
    let hit = |x| query(id, &[Input::Text("textTarget"), Input::Int(origin(0) + x), Input::Int(origin(8) + 10)]);
    assert!(hit(20).is_none());
    assert!(hit(60).is_some());
    for kind in ["selectableTarget", "markupTarget"] {
        let target = |x| query(id, &[Input::Text(kind), Input::Int(origin(0) + x), Input::Int(origin(8) + 10)]);
        assert!(target(20).is_none());
        assert_eq!(target(60), hit(60));
    }
    let cover = query(id, &[Input::Text("lentRow"), Input::Text("cover")]).unwrap();
    let node = u32::from_le_bytes(cover[8..12].try_into().unwrap());
    let pose = [i64::from(node), 0, 1, 0, 0, 0, 1, 0, 40, 0, 1].map(Input::Int);
    let moved = |x| query(id, &[Input::Text("textTarget"), Input::Int(origin(0) + x), Input::Int(origin(8) + 10), Input::List(&pose)]);
    assert!(moved(20).is_some());
    assert!(moved(60).is_none());
    assert!(hit(20).is_none());
    assert!(hit(60).is_some());
    assert!(crate::free(id));
}

#[test]
fn reveal_flash_covers_a_rows_separator_and_stays_inside_its_rounded_card() {
    let document = super::motion_tests::test_document(r#"
        ZStack {
            VStack(spacing: 0) {
                Rect().frame(width: 80, height: 40).id("row")
                Divider()
                Rect().frame(width: 80, height: 40).id("end")
                Spacer().frame(height: 1)
            }.frame(width: 120, height: 82).cornerRadius(20).clip().id("card")
        }
    "#);
    let id = host::tests::hosted_document(&document, 1);
    let card = query(id, &[Input::Text("namedLayer"), Input::Text("card")]).unwrap();
    for (name, y) in [("row", 0.), ("end", 41.)] {
        let flash = query(id, &[Input::Text("revealFlash"), Input::Text(name)]).unwrap();
        let read = |at| f64::from_le_bytes(flash[at..at + 8].try_into().unwrap());
        assert_eq!(&flash[32..40], &card[8..16]);
        assert_eq!([read(0) - read(40), read(8) - read(48), read(16), read(24)], [0., y, 120., 41.]);
    }
    assert!(crate::free(id));
}

#[test]
fn list_height_uses_the_named_scroller_or_the_first_vertical_scroll() {
    let id = super::motion_tests::test_page(r#"
        VStack(spacing: 0) {
            ScrollView { Rect().frame(width: 30, height: 73) }.frame(width: 30, height: 25)
            ScrollView { Rect().frame(width: 30, height: 116) }.frame(width: 30, height: 25).id("lower")
        }
    "#);
    let height = |name, outside| f64::from_le_bytes(query(id, &[Input::Text("listHeight"), name, Input::Bool(outside)]).unwrap().try_into().unwrap());
    assert_eq!(height(Input::Null, false), 73.);
    assert_eq!(height(Input::Text("absent"), false), 73.);
    assert_eq!(height(Input::Text("lower"), false), 116.);
    assert!(height(Input::Text("lower"), true) > 116.);
    assert!(crate::free(id));
}

#[test]
fn theme_wallpaper_is_only_needed_while_a_live_paper_reads_it() {
    use super::{Output, motion_tests};
    let id = motion_tests::test_page(r##"
        state show = true
        VStack {
            Rect().gradient(type: "wallpaper", colors: ["#ff0000"]).frame(width: 10, height: 10).id("explicit")
            if show { Rect().gradient(type: "wallpaper", phase: 5).frame(width: 10, height: 10).id("host") }
        }
    "##);
    let needed = || query(id, &[Input::Text("needsWallpaper")]).unwrap();
    assert_eq!(needed(), [1]);
    let phase = |key| query(id, &[Input::Text("wallpaperPhase"), Input::Text(key)]);
    assert_eq!(phase("host").unwrap(), 5i64.to_le_bytes());
    assert_eq!(phase("explicit").unwrap(), 0i64.to_le_bytes());
    for show in [false, true] {
        assert_eq!(super::step(id, Some(&motion_tests::packet(Some(show), None)), Output::Advance).state, crate::DONE);
        assert_eq!(needed(), [u8::from(show)]);
        assert_eq!(phase("host").is_some(), show);
    }
    assert!(crate::free(id));
}

#[test]
fn a_page_tells_while_a_view_leaves() {
    use super::{Output, motion_tests};
    let id = motion_tests::test_page(r##"
        state show = true
        VStack { if show { Rect().fill("#ff0000").frame(width: 10, height: 10).transition("|fade/9/linear") } }
    "##);
    for show in [true, false] {
        assert_eq!(super::step(id, Some(&motion_tests::packet(Some(show), None)), Output::Advance).state, crate::DONE);
        assert_eq!(query(id, &[Input::Text("leaving")]).unwrap(), [u8::from(!show)]);
    }
    assert!(crate::free(id));
    let still = motion_tests::test_page(r##"
        state show = true
        VStack { if show { Rect().fill("#ff0000").frame(width: 10, height: 10) } }
    "##);
    assert_eq!(super::step(still, Some(&motion_tests::packet(Some(false), None)), Output::Advance).state, crate::DONE);
    assert_eq!(query(still, &[Input::Text("leaving")]).unwrap(), [0]);
    assert!(crate::free(still));
}

#[test]
fn drop_registration_tracks_mounted_handlers() {
    use super::{Output, motion_tests};
    let id = motion_tests::test_page(r#"
        state show = false
        VStack { if show { Rect().frame(width: 100, height: 100).onDropHover { } } }
    "#);
    for show in [false, true, false] {
        assert_eq!(super::step(id, Some(&motion_tests::packet(Some(show), None)), Output::Advance).state, crate::DONE);
        assert_eq!(query(id, &[Input::Text("takesDrops")]).unwrap(), [u8::from(show)]);
    }
    assert!(crate::free(id));
}

#[test]
fn a_page_tells_which_field_takes_a_dropped_text() {
    let id = super::motion_tests::test_page(r#"
        ZStack(alignment: .topLeading) { VStack(spacing: 0) {
            TextField("a").frame(width: 100, height: 40)
            TextField("b").frame(width: 100, height: 40).dropKinds("text").onDrop { }
            TextField("c").secure(true).frame(width: 100, height: 40)
            TextField("d").disabled(true).frame(width: 100, height: 40)
            Rect().frame(width: 100, height: 40)
        } }.fillWidth().fillHeight()
    "#);
    for (row, takes) in [(0, true), (1, false), (2, false), (3, false), (4, false)] {
        let y = Input::Double(f64::from(row) * 40. + 20.);
        assert_eq!(query(id, &[Input::Text("textDrop"), Input::Double(50.), y]) == Some(vec![1]), takes, "{row}");
    }
    assert!(crate::free(id));
}

#[test]
fn a_drop_shield_leaves_out_a_target_that_a_window_scrolls_under_hosted_views() {
    let id = super::motion_tests::test_page(r#"
        ScrollView { Rect().frame(width: 80, height: 40).aboveNatives().onDropHover { } }
    "#);
    for (window, shields) in [(Input::Bool(false), false), (Input::Bool(true), true), (Input::Int(0), false), (Input::Int(1), true), (Input::Null, true)] {
        let area = [Input::Text("dropShield"), Input::Double(0.), Input::Double(0.), Input::Double(200.), Input::Double(200.), window];
        assert_eq!(!query(id, &area).unwrap().is_empty(), shields);
    }
    assert!(crate::free(id));
}

#[test]
fn a_list_that_opens_empty_tells_that_its_rows_take_drops() {
    for (row, takes) in [("Rect().onDrop { }", 1), ("Rect().onDropHover { }", 1), ("Rect()", 0)] {
        let id = super::motion_tests::test_page(&format!(
            "state rows = []\nScrollView {{ List {{ for item in rows key item {{ {row}.frame(height: 40) }} }} }}"
        ));
        assert_eq!(query(id, &[Input::Text("platformNodes"), Input::Bool(false)]).unwrap()[0], takes, "{row}");
        assert_eq!(query(id, &[Input::Text("takesDrops")]).unwrap(), [0]);
        assert!(crate::free(id));
    }
}

#[test]
fn drawn_code_cells_report_only_opaque_public_digits() {
    let id = super::motion_tests::test_page(r#"
        state code = "37"
        VStack(spacing: 0) {
            CodeField(count: 4, code: $code).id("code")
            CodeField(count: 4).secretField("private").id("private")
            VStack { CodeField(count: 4).id("hidden") }.preventsCapture()
        }
    "#);
    let read = |name, time| query(id, &[Input::Text("codeCells"), Input::Text(name), Input::Double(time)]);
    assert_eq!(read("code", 1.).unwrap(), [3, 7, 255, 255]);
    assert!(read("code", f64::NAN).is_none());
    assert!(read("private", 1.).is_none());
    assert!(read("hidden", 1.).is_none());
    assert!(crate::free(id));
}

#[test]
fn linear_bar_reports_the_drawn_parts_and_only_live_tracks() {
    use super::{Output, motion_tests};
    let id = motion_tests::test_page(r#"
        state show = true
        VStack(spacing: 0) {
            Slider(0.25, min: 0, max: 1, lineWidth: 4)
                .linear(show ? ["fetching": 0.5, "ranges": [[0.2, 0.8], [0.9, 1]], "preview": 0.6] : null)
                .frame(width: 200, height: 40).id("track")
        }
    "#);
    let read = || query(id, &[Input::Text("linearBar"), Input::Text("track")]);
    let bytes = read().unwrap();
    assert_eq!(&bytes[..8], &(-1f64).to_le_bytes());
    assert_eq!(&bytes[8..14], &[0, 1, 1, 0, 0, 0]);
    let parts = bytes[14..].chunks_exact(8).map(|v| f64::from_le_bytes(v.try_into().unwrap())).collect::<Vec<_>>();
    assert_eq!(&parts[..8], &[0., 36., 200., 4., 0., 0., 50., 4.]);
    assert_eq!([parts[10], parts[14], parts[16]], [100., 120., 40.]);
    assert!((parts[18] - 120.).abs() < 1e-9);
    assert_eq!(super::step(id, Some(&motion_tests::packet(Some(false), None)), Output::Advance).state, crate::DONE);
    assert!(read().is_none());
    assert!(crate::free(id));
}

#[test]
fn voice_playback_reports_the_current_cycle_and_held_scale() {
    use super::{Output, motion_tests};
    let id = motion_tests::test_page(r#"
        state on = false
        VoiceBlob(level: 0.15, max: 0.3, animated: on).frame(width: 48, height: 48).id("blob")
    "#);
    let read = || query(id, &[Input::Text("voicePlayback"), Input::Text("blob")]).unwrap();
    let value = |bytes: &[u8]| f64::from_le_bytes(bytes[..8].try_into().unwrap());
    assert_eq!(read()[..4], 3u32.to_le_bytes());
    for on in [true, false] {
        assert_eq!(super::step(id, Some(&motion_tests::packet(Some(on), None)), Output::Advance).state, crate::DONE);
        let bytes = read();
        assert_eq!(bytes[31], u8::from(on));
        if on {
            assert!((value(&bytes[40..]) - 1. / 4.25).abs() < 1e-6);
        } else {
            assert_eq!(value(&bytes[bytes.len() - 16..]), 500.);
            assert!((value(&bytes[bytes.len() - 8..]) - 0.1).abs() < 1e-9);
        }
    }
    assert!(crate::free(id));
}

#[cfg(test)]
#[test]
fn a_drawing_has_the_letters_of_its_area() {
    use super::{motion_tests, with_page_snapshot};
    use loom_render::text::editor::Underline;
    use loom_runtime::layout::host_text::{HostTextEntry, HostTextStep};
    use Input::{Int, List, Null, Text};

    let document = motion_tests::test_document(r#"
        state gen = 1
        Text(spans: [["host": "editor", "gen": gen, "text": "ab\ncd"]])
    "#);
    let id = host::tests::hosted_document(&document, 1);
    let editor = crate::text_editor::tests::opened("ab\ncd", 40.);
    crate::text_editor::edit(editor, |editor| editor.underlines.set(3..4, Underline::Marked));
    let send = |generation, step: &[Input<'_>]| {
        let entry = [Text("editor"), Int(generation), Int(0), Int(40), Int(40), Null, Int(0), List(&[List(step)])];
        query(id, &[Text("hostTextLayouts"), List(&[List(&entry)])])
    };
    let stored = |generation| with_page_snapshot(id, |s| s.layout.host_text_layouts.get("editor", generation).cloned()).unwrap();
    let mut step = [Int(3), Int(editor as i64), Int(20), Int(20), Int(2), Null, Int(0), Int(0), Null];
    assert_eq!(send(1, &step), Some(vec![1]));
    let Some(HostTextEntry::Ready(first)) = stored(1) else { panic!() };
    assert_eq!((first.lines, first.baseline), (1, Some(35.)));
    let [HostTextStep::Letters(piece), HostTextStep::Fill { rect, color }] = &first.steps[..] else { panic!() };
    assert_eq!((piece.text.as_str(), piece.x, piece.baseline), ("cd", 0., 35.));
    assert_eq!((rect.x, rect.width, *color), (0., 10., Some([0., 0., 0., 1.])));
    crate::text_editor::edit(editor, |editor| editor.inks.set(4..5, [0., 0., 1., 1.]));
    step[6] = Int(7);
    step[7] = Int(-20);
    step[8] = List(&[Int(1), Int(0), Int(0), Int(1)]);
    assert_eq!(send(2, &step), Some(vec![1]));
    step[4] = Int(0);
    assert!(send(3, &step).is_none());
    step[4] = Int(2);
    let reversed = [Int(4), Int(3)];
    step[5] = List(&reversed);
    assert!(send(3, &step).is_none());
    let shown = [Int(4), Int(5)];
    step[5] = List(&shown);
    assert_eq!(send(4, &step), Some(vec![1]));
    let Some(HostTextEntry::Ready(clipped)) = stored(4) else { panic!() };
    let [HostTextStep::Letters(hidden), HostTextStep::Letters(kept)] = &clipped.steps[..] else { panic!() };
    assert_eq!((hidden.text.as_str(), hidden.color), ("c", Some([0., 0., 0., 0.])));
    assert_eq!((kept.text.as_str(), kept.color), ("d", Some([0., 0., 1., 1.])));
    step[5] = Null;
    assert!(crate::free(editor));
    assert!(send(3, &step).is_none());
    let Some(HostTextEntry::Ready(second)) = stored(2) else { panic!() };
    let [HostTextStep::Letters(c), HostTextStep::Letters(d), HostTextStep::Fill { rect, .. }] = &second.steps[..] else { panic!() };
    assert_eq!((c.text.as_str(), c.x, c.baseline, c.color), ("c", 7., 15., Some([1., 0., 0., 1.])));
    assert_eq!((d.text.as_str(), d.x, d.baseline, d.color), ("d", 17., 15., Some([0., 0., 1., 1.])));
    assert_eq!((rect.x, rect.width), (7., 10.));
    assert!(crate::free(id));
}

#[cfg(test)]
#[test]
fn host_text_layouts_round_trip_validate_replace_and_drop() {
    use super::{Output, frame, library, motion_tests, step, with_page_snapshot};
    use loom_runtime::layout::host_text::{HostTextEntry, HostTextStep};

    let document = motion_tests::test_document(r#"
        state gen = 1
        VStack {
            Text("Other")
            Text(spans: [["host": "msg/1", "gen": gen, "text": "12:34"]])
        }
    "#);
    let id = host::tests::hosted_document(&document, 1);
    let send_step = |names: Option<&[Input<'_>]>, gen_val: Option<i64>| {
        let fields = [Input::Int(0), Input::Bool(false)];
        let mut settings = vec![
            Input::Int(320), Input::Int(240), Input::Int(0), Input::Int(1), Input::Int(2), Input::Int(0),
            Input::Null, Input::Int(1), Input::Null, Input::Null, Input::List(&[]), Input::List(&fields), Input::Null,
        ];
        settings.extend(names.map(Input::List));
        let set_event = gen_val.map(|g| [Input::Int(0), Input::Int(0), Input::Int(g)]);
        let events: Vec<Input<'_>> = set_event.as_ref().map(|e| vec![Input::List(e)]).unwrap_or_default();
        let mut w = frame::Writer(b"LPI1".to_vec());
        library::input(&mut w, Input::List(&[Input::List(&settings), Input::List(&[]), Input::List(&events), Input::List(&[])])).unwrap();
        assert_eq!(step(id, Some(&w.0), Output::Advance).state, crate::DONE);
    };
    let read_needed = || -> Vec<(String, i64)> {
        let bytes = query(id, &[Input::Text("neededHostTexts")]).unwrap();
        let mut at = 0;
        let count = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        at += 4;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let len = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            at += 4;
            let name = std::str::from_utf8(&bytes[at..at + len]).unwrap().to_owned();
            at += len;
            let gen_val = i64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
            at += 8;
            out.push((name, gen_val));
        }
        assert_eq!(at, bytes.len());
        out
    };
    let motion_flag = || query(id, &[Input::Text("needsHostTexts")]) == Some(vec![1]);

    assert!(!motion_flag());
    assert!(read_needed().is_empty());

    let unused_owned: Vec<String> = (0..200).map(|i| format!("unused/{i}")).collect();
    let mut reg_names: Vec<Input<'_>> = vec![Input::Text("msg/1")];
    reg_names.extend(unused_owned.iter().map(|s| Input::Text(s.as_str())));
    send_step(Some(&reg_names), None);
    assert!(motion_flag());
    assert_eq!(read_needed(), vec![("msg/1".to_owned(), 1)]);

    let before = query(id, &[Input::Text("neededHostTexts")]).unwrap();
    let register = |names| query(id, &[Input::Text("neededHostTexts"), Input::List(names)]);
    assert_eq!(register(&[]), Some(0u32.to_le_bytes().to_vec()));
    assert!(!motion_flag());
    assert!(register(&[Input::Text("msg/1"), Input::Int(2)]).is_none());
    assert!(!motion_flag());
    assert_eq!(register(&reg_names), Some(before));
    assert!(motion_flag());

    let fill_step = [
        Input::Int(0), Input::Double(1.25), Input::Double(2.5), Input::Double(30.75), Input::Double(14.5),
        Input::Double(0.25), Input::Double(0.5), Input::Double(0.75), Input::Double(0.9),
    ];
    let explicit_color = [Input::Double(0.1), Input::Double(0.2), Input::Double(0.3), Input::Double(1.0)];
    let letter_step_a = [
        Input::Int(1), Input::Text("12:34"), Input::Text(".SystemUIFont"), Input::Double(11.5),
        Input::Double(600.), Input::Text("tnum"), Input::Double(-0.25), Input::Int(1 | 8),
        Input::List(&explicit_color), Input::Double(3.125), Input::Double(12.75),
    ];
    let letter_step_b = [
        Input::Int(1), Input::Text(" ok"), Input::Text("Georgia"), Input::Double(13.),
        Input::Double(400.), Input::Text(""), Input::Double(0.), Input::Int(0),
        Input::Null, Input::Double(34.5), Input::Double(12.75),
    ];
    let cover_step = [
        Input::Int(2), Input::Double(5.), Input::Double(1.), Input::Double(12.), Input::Double(10.), Input::Null,
    ];
    let steps = [Input::List(&fill_step), Input::List(&letter_step_a), Input::List(&letter_step_b), Input::List(&cover_step)];
    let good_entry = [
        Input::Text("msg/1"), Input::Int(1), Input::Int(0), Input::Double(60.5), Input::Double(17.25),
        Input::Double(12.75), Input::Int(1), Input::List(&steps),
    ];
    let bad_nan = [
        Input::Text("msg/nan"), Input::Int(1), Input::Int(0), Input::Double(f64::NAN), Input::Double(17.),
        Input::Null, Input::Int(1), Input::List(&[]),
    ];
    let bad_empty = [
        Input::Text(""), Input::Int(1), Input::Int(0), Input::Double(10.), Input::Double(10.),
        Input::Null, Input::Int(1), Input::List(&[]),
    ];
    let bad_flags = [Input::Text("msg/1"), Input::Int(1), Input::Int(9)];
    let bad_step_tag = [Input::Int(7)];
    let bad_steps = [Input::List(&bad_step_tag)];
    let bad_step_entry = [
        Input::Text("msg/1"), Input::Int(1), Input::Int(0), Input::Double(10.), Input::Double(10.),
        Input::Null, Input::Int(1), Input::List(&bad_steps),
    ];

    for bad in [&bad_flags[..], &bad_step_entry[..]] {
        assert!(query(id, &[Input::Text("hostTextLayouts"), Input::List(&[Input::List(bad)])]).is_none());
    }
    assert_eq!(read_needed(), vec![("msg/1".to_owned(), 1)]);

    let cached_texts = || {
        let handle = find::<PageHandle>(id).unwrap();
        let guard = handle.try_lock().unwrap();
        guard.as_ref().unwrap().metrics.hosted_text_count()
    };
    let resources_before = with_page_snapshot(id, |s| s.resources).unwrap();
    let count_before = cached_texts();
    assert!(count_before >= 2);
    assert_eq!(
        query(
            id,
            &[
                Input::Text("hostTextLayouts"),
                Input::List(&[Input::List(&bad_nan), Input::List(&bad_empty), Input::List(&good_entry)]),
            ],
        ),
        Some(vec![1])
    );
    assert!(matches!(
        with_page_snapshot(id, |s| s.layout.host_text_layouts.get("msg/nan", 1).cloned()).unwrap(),
        Some(HostTextEntry::Complex)
    ));
    assert!(with_page_snapshot(id, |s| s.layout.host_text_layouts.get("", 1).is_none()).unwrap());
    assert_eq!(cached_texts(), count_before - 1);
    assert_eq!(with_page_snapshot(id, |s| s.resources).unwrap(), resources_before);
    assert!(!motion_flag());
    assert!(read_needed().is_empty());

    let stored = with_page_snapshot(id, |s| s.layout.host_text_layouts.get("msg/1", 1).cloned()).unwrap();
    let Some(HostTextEntry::Ready(layout)) = stored else { panic!("expected ready layout") };
    assert_eq!((layout.size.width, layout.size.height, layout.baseline, layout.lines), (60.5, 17.25, Some(12.75), 1));
    assert_eq!(layout.steps.len(), 4);
    assert!(matches!(layout.steps[0], HostTextStep::Fill { rect, color } if rect.x == 1.25 && color == Some([0.25, 0.5, 0.75, 0.9])));
    assert!(matches!(&layout.steps[1], HostTextStep::Letters(p) if p.text == "12:34" && p.font.size == 11.5 && p.font.features == "tnum" && p.color == Some([0.1, 0.2, 0.3, 1.0])));
    assert!(matches!(&layout.steps[2], HostTextStep::Letters(p) if p.text == " ok" && p.color.is_none()));
    assert!(matches!(layout.steps[3], HostTextStep::Cover { rect, color } if rect.x == 5. && color.is_none()));

    assert_eq!(
        query(id, &[Input::Text("dropHostTexts"), Input::List(&[Input::Text("msg/1")])]),
        Some(vec![1])
    );
    assert!(motion_flag());
    assert_eq!(read_needed(), vec![("msg/1".to_owned(), 1)]);
    assert!(with_page_snapshot(id, |s| s.layout.host_text_layouts.get("msg/1", 1).is_none()).unwrap());

    let plain = [Input::Text("msg/1"), Input::Int(1), Input::Int(2)];
    assert_eq!(query(id, &[Input::Text("hostTextLayouts"), Input::List(&[Input::List(&plain)])]), Some(vec![1]));
    assert!(!motion_flag());
    assert!(matches!(
        with_page_snapshot(id, |s| s.layout.host_text_layouts.get("msg/1", 1).cloned()).unwrap(),
        Some(HostTextEntry::Plain)
    ));

    send_step(None, Some(2));
    assert!(motion_flag());
    assert_eq!(read_needed(), vec![("msg/1".to_owned(), 2)]);
    assert!(matches!(
        with_page_snapshot(id, |s| s.layout.host_text_layouts.get("msg/1", 1).cloned()).unwrap(),
        Some(HostTextEntry::Plain)
    ));

    let complex = [Input::Text("msg/1"), Input::Int(2), Input::Int(1)];
    assert_eq!(query(id, &[Input::Text("hostTextLayouts"), Input::List(&[Input::List(&complex)])]), Some(vec![1]));
    assert!(matches!(
        with_page_snapshot(id, |s| s.layout.host_text_layouts.get("msg/1", 2).cloned()).unwrap(),
        Some(HostTextEntry::Complex)
    ));
    assert!(matches!(
        with_page_snapshot(id, |s| s.layout.host_text_layouts.get("msg/1", 1).cloned()).unwrap(),
        Some(HostTextEntry::Plain)
    ));

    send_step(Some(&[]), None);
    assert!(!motion_flag());
    assert!(read_needed().is_empty());
    assert!(with_page_snapshot(id, |s| s.layout.host_text_layouts.is_empty()).unwrap());
    assert!(crate::free(id));

    let many_doc = motion_tests::test_document(r#"
        VStack(spacing: 0) {
            for i in range(0, 520) {
                Text(spans: [["host": "m/" + str(i), "gen": 1, "text": "x"]]).frame(height: 10)
            }
        }
    "#);
    let many_id = host::tests::hosted_document(&many_doc, 1);
    let many_owned: Vec<String> = (0..520).map(|i| format!("m/{i}")).collect();
    let many_names: Vec<Input<'_>> = many_owned.iter().map(|s| Input::Text(s.as_str())).collect();
    let fields = [Input::Int(0), Input::Bool(false)];
    let settings = [
        Input::Int(320), Input::Int(20000), Input::Int(0), Input::Int(1), Input::Int(2), Input::Int(0),
        Input::Null, Input::Int(1), Input::Null, Input::Null, Input::List(&[]), Input::List(&fields), Input::Null,
        Input::List(&many_names),
    ];
    let mut w = frame::Writer(b"LPI1".to_vec());
    library::input(&mut w, Input::List(&[Input::List(&settings), Input::List(&[]), Input::List(&[]), Input::List(&[])])).unwrap();
    assert_eq!(step(many_id, Some(&w.0), Output::Advance).state, crate::DONE);
    let bytes = query(many_id, &[Input::Text("neededHostTexts")]).unwrap();
    let count = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
    assert_eq!(count, loom_runtime::layout::host_text::MAX_BATCH);
    let many_entries: Vec<[Input<'_>; 3]> = (0..count).map(|i| [Input::Text(many_owned[i].as_str()), Input::Int(1), Input::Int(2)]).collect();
    let many_batch: Vec<Input<'_>> = many_entries.iter().map(|e| Input::List(e)).collect();
    assert_eq!(query(many_id, &[Input::Text("hostTextLayouts"), Input::List(&many_batch)]), Some(vec![1]));
    assert_eq!(query(many_id, &[Input::Text("needsHostTexts")]), Some(vec![0]));
    let bytes = query(many_id, &[Input::Text("neededHostTexts")]).unwrap();
    assert_eq!(u32::from_le_bytes(bytes[0..4].try_into().unwrap()), 0);
    assert!(crate::free(many_id));
}

#[test]
fn mark_text_stores_validates_and_clears_host_selection_rects() {
    use crate::with_page_snapshot;
    let doc = super::motion_tests::test_document(r#"VStack { Text("hello").selectable().id("t") }"#);
    let id = super::host::tests::hosted_document(&doc, 1);
    let (n0, n1) = with_page_snapshot(id, |s| (i64::from(s.session.instances()[0].node.0), i64::from(s.session.instances()[1].node.0))).unwrap();
    let way = [Input::Int(n0), Input::Int(0), Input::Null, Input::Int(n1), Input::Int(0), Input::Null];
    let rect_a = [Input::Double(2.), Input::Double(3.), Input::Double(40.), Input::Double(16.)];
    let rect_b = [Input::Double(0.), Input::Double(19.), Input::Double(25.), Input::Double(16.)];
    let bad = [Input::Double(0.), Input::Double(0.), Input::Double(-1.), Input::Double(10.)];
    assert_eq!(query(id, &[Input::Text("markText"), Input::List(&way), Input::Int(0), Input::Int(5), Input::Int(0x1122_3344), Input::List(&[Input::List(&bad)])]), None);
    let boxes1 = [Input::List(&rect_a)];
    assert_eq!(query(id, &[Input::Text("markText"), Input::List(&way), Input::Int(0), Input::Int(5), Input::Int(0x1122_3344), Input::List(&boxes1)]), Some(vec![1]));
    let (m1, r1) = with_page_snapshot(id, |s| (s.layout.marked_text(1), s.layout.marked_rects(1).to_vec())).unwrap();
    assert_eq!(r1, vec![loom_runtime::model::Frame { x: 2., y: 3., width: 40., height: 16. }]);
    let stamp1 = m1.unwrap().stamp;
    assert_ne!(stamp1, 0);
    let boxes2 = [Input::List(&rect_a), Input::List(&rect_b)];
    assert_eq!(query(id, &[Input::Text("markText"), Input::List(&way), Input::Int(0), Input::Int(5), Input::Int(0x1122_3344), Input::List(&boxes2)]), Some(vec![1]));
    let (m2, r2) = with_page_snapshot(id, |s| (s.layout.marked_text(1), s.layout.marked_rects(1).to_vec())).unwrap();
    assert_eq!(r2.len(), 2);
    assert_ne!(m2.unwrap().stamp, stamp1);
    assert_eq!(query(id, &[Input::Text("markText")]), Some(vec![1]));
    let (m3, r3) = with_page_snapshot(id, |s| (s.layout.marked_text(1), s.layout.marked_rects(1).to_vec())).unwrap();
    assert_eq!(m3, None);
    assert!(r3.is_empty());
    assert!(crate::free(id));
}

#[test]
fn reveal_and_scroll_queries_round_trip_through_observe() {
    let id = super::motion_tests::test_page(r#"ScrollView {
        VStack(spacing: 0) {
            Rect().frame(height: 120)
            Rect().frame(height: 40).id("target")
            Rect().frame(height: 600)
        }.fillWidth()
    }.id("feed").fillWidth().fillHeight()"#);
    assert_eq!(query(id, &[Input::Text("revealReady"), Input::Text("target")]), Some(vec![1]));
    assert_eq!(query(id, &[Input::Text("revealReady"), Input::Text("missing")]), Some(vec![0]));
    let scroll = query(id, &[Input::Text("scrollInstance"), Input::Text("feed")]).unwrap();
    let scroll_at = u32::from_le_bytes(scroll.try_into().unwrap());
    assert_eq!(query(id, &[Input::Text("scrollInstance"), Input::Null]), Some(scroll_at.to_le_bytes().to_vec()));
    assert_eq!(query(id, &[Input::Text("scrollInstance"), Input::Text("missing")]), None);
    let any_scroll = query(id, &[Input::Text("revealLocation"), Input::Text("target"), Input::Null]).unwrap();
    assert_eq!(any_scroll.len(), 48);
    let in_feed = query(id, &[Input::Text("revealLocation"), Input::Text("target"), Input::Int(i64::from(scroll_at))]).unwrap();
    assert_eq!(in_feed.len(), 48);
    assert_eq!(f64::from_le_bytes(in_feed[32..40].try_into().unwrap()), 120.);
    assert_eq!(query(id, &[Input::Text("revealLocation"), Input::Text(""), Input::Null]), None);
    assert_eq!(query(id, &[Input::Text("revealLocation"), Input::Text("missing"), Input::Null]), None);
    assert!(crate::free(id));
}

#[test]
fn physics_budget_and_scroll_enqueue_round_trip_through_observe() {
    let id = super::motion_tests::test_page(r#"ScrollView {
        VStack(spacing: 0) {
            Rect().frame(height: 120).id("first")
            Rect().frame(height: 40).id("target")
            Rect().frame(height: 600)
        }.fillWidth()
    }.id("feed").fillWidth().fillHeight()"#);
    assert_eq!(query(id, &[Input::Text("physicsBudget"), Input::Int(1), Input::Bool(true), Input::Bool(true)]), Some(Vec::new()));
    assert_eq!(query(id, &[
        Input::Text("physicsBudget"), Input::Int(2), Input::Bool(true), Input::Bool(true),
        Input::Int(300), Input::Int(100), Input::Int(300), Input::Int(4),
        Input::Double(2.), Input::Double(60.), Input::Double(4.), Input::Int(8), Input::Int(4), Input::Double(120.),
        Input::Int(64), Input::Int(256), Input::Double(60.), Input::Double(60.), Input::Int(2), Input::Double(40.),
        Input::Int(3), Input::Double(60.), Input::Int(64), Input::Int(65_536), Input::Int(64), Input::Bool(true),
    ]), Some(Vec::new()));
    assert_eq!(query(id, &[Input::Text("physicsBudget"), Input::Int(2), Input::Bool(true), Input::Bool(true), Input::Int(1)]), None);
    let preview = query(id, &[Input::Text("scrollEnqueue"), Input::Text("feed"), Input::Int(2), Input::Text(""), Input::Double(80.), Input::Bool(false), Input::Double(f64::NAN), Input::Bool(false)]).unwrap();
    assert_eq!(preview.len(), 29);
    assert_eq!(f64::from_le_bytes(preview[20..28].try_into().unwrap()), 80.);
    assert_eq!(query(id, &[Input::Text("scrollEnqueue"), Input::Text("feed"), Input::Int(2), Input::Text(""), Input::Double(80.), Input::Bool(false), Input::Double(f64::NAN), Input::Bool(true)]), Some(Vec::new()));
    assert_eq!(query(id, &[Input::Text("scrollEnqueue"), Input::Text("target"), Input::Int(6), Input::Text("first"), Input::Double(0.), Input::Bool(false), Input::Double(f64::NAN), Input::Bool(true)]), Some(Vec::new()));
    assert_eq!(query(id, &[Input::Text("scrollEnqueue"), Input::Text("feed"), Input::Int(99), Input::Text(""), Input::Double(0.), Input::Bool(false), Input::Double(f64::NAN), Input::Bool(true)]), None);
    assert!(crate::free(id));
}

#[cfg(test)]
const HOLD: u8 = 1;
#[cfg(test)]
const CLEAR: u8 = 2;
#[cfg(test)]
const RELEASE: u8 = 4;
#[cfg(test)]
const RESET: u8 = 8;

#[cfg(test)]
fn strip_turn(id: u64, phase: i64, momentum: i64, delta: (f64, f64), replayed: bool) -> (u8, bool) {
    let reply = query(id, &[
        Input::Text("stripTurn"), Input::Double(210.), Input::Double(350.), Input::Null, Input::Double(0.),
        Input::Int(phase), Input::Int(momentum), Input::Double(delta.0), Input::Double(delta.1), Input::Bool(true), Input::Bool(replayed),
    ]).unwrap();
    (reply[0], reply.len() == 5)
}

#[cfg(test)]
fn strip_page(modifiers: &str) -> u64 {
    super::motion_tests::test_page(&format!(
        r#"ScrollView(.horizontal) {{ Rect().frame(width: 2000, height: 700) }}{modifiers}.id("strip").frame(width: 100, height: 700)"#
    ))
}

#[test]
fn undecided_strip_turns_release_the_native_events_on_a_vertical_move() {
    let id = strip_page(".stripWheel()");
    assert_eq!(strip_turn(id, 1, 0, (0., 0.), false), (HOLD | CLEAR | RESET, true));
    assert_eq!(strip_turn(id, 4, 0, (0., 0.), false), (HOLD, true));
    assert_eq!(strip_turn(id, 4, 0, (0., 9.), false), (CLEAR | RELEASE | RESET, false));
    assert_eq!(strip_turn(id, 4, 0, (30., 0.), false), (CLEAR, false));
    assert_eq!(strip_turn(id, 1, 0, (30., 0.), false), (CLEAR | RESET, true));
    assert_eq!(strip_turn(id, 4, 0, (0., 30.), false), (CLEAR, true));
    assert_eq!(query(id, &[Input::Text("stripTurn"), Input::Text("bad")]), None);
    assert!(crate::free(id));
}

#[cfg(test)]
fn strip_move(id: u64, query_of: &[Input<'_>]) -> Option<(f64, bool)> {
    let reply = query(id, query_of)?;
    Some((f64::from_le_bytes(reply.get(..8)?.try_into().ok()?), reply[8] != 0))
}

#[test]
fn a_page_stretches_its_strip_from_the_events_delta_and_phases() {
    let id = super::motion_tests::test_page(r#"ScrollView(.horizontal) { Rect().frame(width: 820, height: 700) }.elastic(true).id("strip")"#);
    let stretch = |continuing, offset, delta, phase, at| strip_move(id, &[
        Input::Text("stripStretch"), Input::Bool(continuing), Input::Double(offset), Input::Double(2.), Input::Double(at),
        Input::Double(delta), Input::Double(at), Input::Int(phase),
    ]);
    let settle = |offset, now| strip_move(id, &[Input::Text("stripSettle"), Input::Double(offset), Input::Double(now)]);
    assert_eq!(stretch(false, 0., -30., 1, 10.), None);
    assert!(strip_turn(id, 1, 0, (-30., 0.), false).1);
    assert_eq!(stretch(false, 0., -30., 1, 10.), Some((30., false)));
    assert_eq!(stretch(true, 370., -20., 0, 10.02), Some((390., false)));
    assert_eq!(settle(390., 10.03), None);
    assert_eq!(stretch(true, 390., -20., 0, 10.04), Some((390., true)));
    assert!(settle(390., 10.1).unwrap().0 > 400.);
    assert_eq!(settle(400., 30.), Some((400., false)));
    assert_eq!(stretch(false, 0., 100., 1, 31.).map(|m| (m.0 < -5., m.1)), Some((true, false)));
    assert_eq!(query(id, &[Input::Text("stripRelease"), Input::Double(-40.), Input::Double(2.), Input::Double(31.1)]), Some(vec![1]));
    assert!(crate::free(id));

    let stiff = strip_page("");
    assert!(strip_turn(stiff, 1, 0, (-30., 0.), false).1);
    assert_eq!(query(stiff, &[
        Input::Text("stripStretch"), Input::Bool(false), Input::Double(0.), Input::Double(2.), Input::Double(10.),
        Input::Double(30.), Input::Double(10.), Input::Int(1),
    ]), Some(Vec::new()));
    assert!(crate::free(stiff));
}

#[test]
fn the_host_applies_a_strip_stretch_to_its_presented_content() {
    use super::stage::{Stage, Reply};
    use loom_render::{list::Surface as PaintSurface, scene_drawing::SceneDrawing, software};
    let mut stage = Stage::open(r#"ScrollView {
        VStack(spacing: 0) {
            Rect().frame(height: 300).fillWidth()
            ScrollView(.horizontal, wheel: "horizontal") {
                for i in range(12) key i { Rect().frame(width: 90, height: 74).background(.card).id("t\(i)") }
            }.id("strip").elastic("leading")
            Rect().frame(height: 400).fillWidth()
        }
    }"#);
    stage.size = [300., 400.];
    stage.wear(&[("card", [0.2, 0.4, 1., 1.])]);
    stage.draw(0., &[]);
    let rect = |id| Reply(&query(id, &[Input::Text("drawnFrame"), Input::Text("t0")]).unwrap()).number();
    let initial_x = rect(stage.id);
    let alpha = |stage: &Stage, x: usize| stage.page(|live| {
        let snapshot = live.page.snapshot().unwrap();
        let scene = snapshot.display.drawing().unwrap();
        let frame = loom_runtime::model::Frame { width: 300., height: 400., ..Default::default() };
        let drawing = SceneDrawing::new(scene, frame, &(), snapshot.display).unwrap();
        let surface = PaintSurface { width: 300., height: 400., scale: 1., effects: true };
        let image = software::paint(surface, drawing.list(), &drawing.content).unwrap();
        image.bgra()[(330 * 300 + x) * 4 + 3]
    });
    assert_eq!(alpha(&stage, 0), 255);
    for (index, delta) in [-30., 30., 100., 100., 100., 100.].into_iter().enumerate() {
        let phase = if index == 0 { 1 } else { 4 };
        let now = 1. + index as f64 * 0.02;
        let reply = query(stage.id, &[
            Input::Text("stripTurn"), Input::Double(150.), Input::Double(330.), Input::Null,
            Input::Double(0.), Input::Int(phase), Input::Int(0),
            Input::Double(delta), Input::Double(0.), Input::Bool(true), Input::Bool(false)
        ]).unwrap();
        assert_eq!(reply.len(), 5);
        let offset = stage.offset("strip");
        let (target, _) = strip_move(stage.id, &[
            Input::Text("stripStretch"), Input::Bool(index != 0), Input::Double(offset),
            Input::Double(2.), Input::Double(now), Input::Double(delta), Input::Double(now), Input::Int(phase)
        ]).unwrap();
        if target != stage.offset("strip") { stage.scroll("strip", target); }
        stage.draw(now, &[]);
        let actual = stage.offset("strip");
        let x = rect(stage.id);
        assert_eq!(actual, target, "the host's rendered strip keeps the motion answer");
        assert_eq!(x, initial_x - target);
        assert_eq!(alpha(&stage, 0), if target < 0. { 0 } else { 255 });
        assert_eq!(alpha(&stage, 100), 255);
    }
    let held = stage.offset("strip");
    assert!(held < -5.);
    stage.draw(1.11, &[]);
    assert_eq!(stage.offset("strip"), held);
    assert_eq!(rect(stage.id), initial_x - held);
    stage.size = [301., 400.];
    stage.draw(1.115, &[]);
    assert_eq!(stage.offset("strip"), held);
    stage.size = [300., 400.];

    assert_eq!(query(stage.id, &[Input::Text("stripRelease"), Input::Double(held), Input::Double(2.), Input::Double(1.12)]), Some(vec![1]));
    for now in [1.17, 1.22, 1.32, 1.52, 2.12, 4.12] {
        let (target, settling) = strip_move(stage.id, &[
            Input::Text("stripSettle"), Input::Double(stage.offset("strip")), Input::Double(now),
        ]).unwrap();
        if target != stage.offset("strip") { stage.scroll("strip", target); }
        stage.draw(now, &[]);
        assert_eq!(stage.offset("strip"), target);
        assert_eq!(rect(stage.id), initial_x - target);
        if !settling { break; }
    }
    assert_eq!(stage.offset("strip"), 0.);
    stage.scroll("strip", 1000.);
    stage.draw(5., &[]);
    assert_eq!(stage.offset("strip"), 780.); // the trailing edge is stiff
    stage.scroll("strip", -100.);
    stage.draw(6., &[]);
    assert_eq!(stage.offset("strip"), 0.); // ordinary host scrolls remain clamped
}

#[cfg(test)]
fn offered_strip_pull(stage: &super::stage::Stage, y: f64, offset: f64, now: f64) -> f64 {
    let reply = query(stage.id, &[
        Input::Text("stripTurn"), Input::Double(80.), Input::Double(y), Input::Null,
        Input::Double(0.), Input::Int(1), Input::Int(0),
        Input::Double(100.), Input::Double(0.), Input::Bool(true), Input::Bool(false),
    ]).unwrap();
    assert_eq!(reply.len(), 5);
    strip_move(stage.id, &[
        Input::Text("stripStretch"), Input::Bool(false), Input::Double(offset),
        Input::Double(2.), Input::Double(now), Input::Double(100.), Input::Double(now), Input::Int(1),
    ]).unwrap().0
}

#[test]
fn an_offered_strip_stretch_is_only_for_its_matching_host_delta() {
    use super::stage::Stage;
    let mut stage = Stage::ready(r#"VStack(spacing: 0) {
        ScrollView(.horizontal) { Rect().frame(width: 800, height: 80) }.elastic(true).id("strip")
        ScrollView(.horizontal) { Rect().frame(width: 800, height: 80) }.elastic(true).id("other")
    }"#);
    let answer = offered_strip_pull(&stage, 30., 0., 1.);
    assert!(answer < 0.);
    stage.scroll("other", answer);
    stage.draw(1., &[]);
    assert_eq!(stage.offset("other"), 0.);
    stage.scroll("strip", answer);
    stage.draw(1.1, &[]);
    assert_eq!(stage.offset("strip"), 0.); // a previous render discarded the offer

    let answer = offered_strip_pull(&stage, 30., 0., 2.);
    stage.scroll("strip", answer * 2.);
    stage.draw(2., &[]);
    assert_eq!(stage.offset("strip"), 0.); // a different delta cannot use the offer
    stage.scroll("strip", answer);
    stage.draw(2.1, &[]);
    assert_eq!(stage.offset("strip"), 0.);

    let answer = offered_strip_pull(&stage, 30., -1000., 3.);
    assert!(answer < 0.);
    stage.scroll("strip", answer);
    stage.draw(3., &[]);
    assert_eq!(stage.offset("strip"), 0.); // a fabricated starting offset is not accepted

    let answer = offered_strip_pull(&stage, 30., 0., 4.);
    stage.scroll("other", answer);
    stage.scroll("strip", answer);
    stage.draw(4., &[]);
    assert_eq!(stage.offset("other"), 0.);
    assert_eq!(stage.offset("strip"), answer);
    stage.scroll("strip", answer * 2.);
    stage.draw(4.1, &[]);
    assert_eq!(stage.offset("strip"), 0.); // the matching answer was consumed once
}

#[test]
fn a_strip_stretch_cannot_move_a_replacement_or_stiff_strip_or_pager() {
    use super::stage::Stage;
    let mut stage = Stage::ready(r#"state replacement = 0
        VStack(spacing: 0) {
            for i in [replacement] key i {
                ScrollView(.horizontal) { Rect().frame(width: 800, height: 80) }.elastic(true).id("strip")
            }
            ScrollView(.horizontal) { Rect().frame(width: 800, height: 80) }.id("stiff")
        }"#);
    let original = stage.identity("strip");
    let answer = offered_strip_pull(&stage, 30., 0., 1.);
    stage.draw(1., &[("replacement", Input::Int(1))]);
    assert_ne!(stage.identity("strip"), original);
    stage.scroll("strip", answer);
    stage.scroll("stiff", answer);
    stage.draw(1.1, &[]);
    assert_eq!(stage.offset("strip"), 0.);
    assert_eq!(stage.offset("stiff"), 0.);

    let mut pager = Stage::ready(r#"state page = 0
        Pager(selection: $page) { Rect(); Rect() }.frame(width: 200, height: 200).id("pager")"#);
    pager.scroll("pager", answer);
    pager.draw(1., &[]);
    assert_eq!(pager.offset("pager"), 0.);
}

#[test]
fn segment_wheel_replay_does_not_buffer_the_trackpad_again_in_a_strip() {
    let id = strip_page(".stripWheel()");
    assert_eq!(strip_turn(id, 1, 0, (0., 0.), true), (CLEAR | RESET, false));
    assert_eq!(strip_turn(id, 4, 0, (0., -1.), true), (CLEAR, false));
    assert_eq!(strip_turn(id, 4, 0, (0., -4.), false), (CLEAR, false));
    assert_eq!(strip_turn(id, 1, 0, (0., 0.), false), (HOLD | CLEAR | RESET, true));
    assert!(crate::free(id));
}

#[test]
fn a_plain_strip_takes_a_vertical_gesture_and_its_momentum() {
    let id = strip_page("");
    assert_eq!(strip_turn(id, 1, 0, (0., 9.), true), (CLEAR | RESET, true));
    assert_eq!(strip_turn(id, 8, 0, (0., 0.), false), (CLEAR, true));
    assert_eq!(strip_turn(id, 0, 4, (0., 9.), false), (CLEAR, true));
    assert!(crate::free(id));
}

#[test]
fn segment_spell_audio_and_model_pixels_round_trip_through_observe() {
    let (id, (x, y)) = super::host::tests::wheel_page();
    let step = query(id, &[
        Input::Text("segmentTurn"), Input::Double(x), Input::Double(y), Input::Null, Input::Double(0.),
        Input::Int(0), Input::Int(0), Input::Double(-15.), Input::Double(0.), Input::Bool(false), Input::Bool(true),
    ]).unwrap();
    assert_eq!(step.len(), 1);
    assert_eq!(step[0] & 3, 3);
    assert_eq!(query(id, &[Input::Text("segmentTurn"), Input::Text("bad")]), None);

    let speller = crate::spelling::given(b"SET UTF-8\n", b"1\nhello\n");
    assert_ne!(speller.id, 0);
    let spelled = query(id, &[
        Input::Text("pageSpell"), Input::Int(speller.id as i64), Input::Int(0),
        Input::Bool(true), Input::Bool(false), Input::Null,
    ]).unwrap();
    assert_eq!(spelled.len(), 33);
    assert_eq!(spelled[24] & 4, 0);
    assert_eq!(u64::from_le_bytes(spelled[25..33].try_into().unwrap()), 0);
    assert_eq!(query(id, &[
        Input::Text("pageSpell"), Input::Int(0), Input::Int(0),
        Input::Bool(true), Input::Bool(false), Input::Null,
    ]), None);
    assert!(crate::free(speller.id));

    let mut audio_req = Writer(b"LPI1".to_vec());
    audio_req.byte(6).unwrap();
    audio_req.count(4).unwrap();
    for value in [Input::Text("pageAudio"), Input::Bool(false), Input::Bool(true), Input::Bool(true)] {
        super::library::input(&mut audio_req, value).unwrap();
    }
    let audio_answer = super::observe(0, Some(&audio_req.0));
    assert_eq!(audio_answer.state, 0);
    assert_eq!(audio_answer.length, 1);
    assert!(crate::free(audio_answer.id));

    let mut model_head = Writer(b"LPI1".to_vec());
    model_head.byte(6).unwrap();
    model_head.count(5).unwrap();
    for value in [Input::Text("modelPixels"), Input::Double(120.), Input::Double(120.), Input::Int(240), Input::Int(240)] {
        super::library::input(&mut model_head, value).unwrap();
    }
    let mut model_req = b"LPB1".to_vec();
    model_req.extend((model_head.0.len() as u32).to_le_bytes());
    model_req.extend(&model_head.0);
    assert_eq!(super::observe(id, Some(&model_req)).state, crate::REFUSED_ANSWER.state);
    assert!(crate::free(id));

    let scene = super::motion_tests::test_page(r#"Scene3D(camera: .perspective(position: [0, 0, 2], target: [0, 0, 0])) {
        Model("demo.glb")
    }.frame(width: 120, height: 120)"#);
    let mut valid_req = b"LPB1".to_vec();
    valid_req.extend((model_head.0.len() as u32).to_le_bytes());
    valid_req.extend(&model_head.0);
    valid_req.extend(loom_render::scene_pictures::demo_model(false));
    let pixels = super::observe(scene, Some(&valid_req));
    assert_eq!(pixels.state, 0);
    assert_eq!(pixels.length, 240 * 240 * 4);
    assert!(crate::free(pixels.id));
    assert!(crate::free(scene));
}

#[test]
fn access_in_and_access_tree_round_trip_through_observe() {
    let doc = super::motion_tests::test_document(r#"
        VStack(spacing: 0) {
            Text("Public").frame(width: 100, height: 30)
            Text("Private").accessibility(role: "sensitive").id("private").frame(width: 100, height: 30)
            Text("").secretText("code").id("secret").frame(width: 100, height: 30)
        }"#);
    let id = super::host::tests::hosted_document(&doc, 1);
    let secret_index = crate::with_page_snapshot(id, |s| {
        s.layout.unique_instance(s.session, "secret", None).ok()?[0]
    }).flatten().unwrap() as i64;
    let frame_bytes = query(id, &[Input::Text("frame"), Input::Text("private")]).unwrap();
    let f = |i: usize| f64::from_le_bytes(frame_bytes[i * 8..(i + 1) * 8].try_into().unwrap());
    let hit_point = (f(0) + f(2) / 2., f(1) + f(3) / 2.);

    let plain_in = query(id, &[
        Input::Text("accessIn"), Input::Bool(false), Input::Double(0.), Input::Double(0.), Input::Double(320.), Input::Double(480.), Input::List(&[]),
    ]).unwrap();
    assert!(plain_in.windows(6).any(|w| w == b"Public"));
    assert!(!plain_in.windows(7).any(|w| w == b"Private"));

    let nonce = "1234567890123456789";
    let recited = [Input::Text(nonce), Input::Int(secret_index)];
    let sensitive_in = query(id, &[
        Input::Text("accessIn"), Input::Bool(true), Input::Double(0.), Input::Double(0.), Input::Double(320.), Input::Double(480.), Input::List(&recited),
    ]).unwrap();
    assert!(sensitive_in.windows(7).any(|w| w == b"Private"));
    let marker = format!("\u{e000}{nonce}.{secret_index}\u{e001}");
    assert!(sensitive_in.windows(marker.len()).any(|w| w == marker.as_bytes()));
    assert_eq!(query(id, &[
        Input::Text("accessIn"), Input::Bool(false), Input::Double(0.), Input::Double(0.), Input::Double(320.), Input::Double(480.), Input::List(&[Input::Text("bad")]),
    ]), None);
    assert_eq!(query(id, &[
        Input::Text("accessIn"), Input::Bool(false), Input::Double(0.), Input::Double(0.), Input::Double(320.), Input::Double(480.), Input::List(&[Input::Int(1)]),
    ]), None);

    let plain_tree = query(id, &[
        Input::Text("accessTree"), Input::Bool(false),
        Input::Double(0.), Input::Double(0.), Input::Double(320.), Input::Double(480.),
        Input::Double(0.), Input::Null, Input::Null, Input::Null, Input::Null,
        Input::List(&[]), Input::List(&[]),
    ]).unwrap();
    assert!(plain_tree.windows(6).any(|w| w == b"Public"));
    assert!(!plain_tree.windows(7).any(|w| w == b"Private"));
    assert_eq!(u32::from_le_bytes(plain_tree[4..8].try_into().unwrap()), u32::MAX);

    let hit_tree = query(id, &[
        Input::Text("accessTree"), Input::Bool(true),
        Input::Double(0.), Input::Double(0.), Input::Double(320.), Input::Double(480.),
        Input::Double(0.), Input::Null, Input::Double(hit_point.0), Input::Double(hit_point.1), Input::Null,
        Input::List(&recited), Input::List(&[]),
    ]).unwrap();
    assert!(hit_tree.windows(7).any(|w| w == b"Private"));
    assert!(hit_tree.windows(marker.len()).any(|w| w == marker.as_bytes()));
    assert_ne!(u32::from_le_bytes(hit_tree[4..8].try_into().unwrap()), u32::MAX);
    let raw_surface = super::SpokenSurface {
        bounds: crate::scroll::ControlRect { x: 0., y: 0., width: 320., height: 480. },
        shown: 0.,
        slide: u32::MAX,
    };
    let nonce_value: u64 = nonce.parse().unwrap();
    let raw_words = [(nonce_value >> 32) as u32, nonce_value as u32, secret_index as u32];
    let direct_tree = super::recited_tree(id, true, raw_surface, hit_point.0, hit_point.1, u64::MAX, &raw_words, &[]);
    let mut direct_bytes = vec![0; direct_tree.length];
    assert!(crate::loom_bridge_read(direct_tree.id, direct_bytes.as_mut_ptr(), direct_bytes.len()));
    assert!(crate::loom_bridge_free(direct_tree.id));
    assert_eq!(hit_tree, direct_bytes);
    let direct_in = super::accessibility_in(id, true, Frame { x: 0., y: 0., width: 320., height: 480. }, &raw_words);
    let mut direct_in_bytes = vec![0; direct_in.length];
    assert!(crate::loom_bridge_read(direct_in.id, direct_in_bytes.as_mut_ptr(), direct_in_bytes.len()));
    assert!(crate::loom_bridge_free(direct_in.id));
    assert_eq!(sensitive_in, direct_in_bytes);

    assert_eq!(query(id, &[
        Input::Text("accessTree"), Input::Bool(false),
        Input::Double(0.), Input::Double(0.), Input::Double(200.), Input::Double(120.),
        Input::Double(0.), Input::Null, Input::Null, Input::Null, Input::Text("bad"),
        Input::List(&[]), Input::List(&[]),
    ]), None);
    assert_eq!(query(id, &[
        Input::Text("accessTree"), Input::Bool(false),
        Input::Double(0.), Input::Double(0.), Input::Double(200.), Input::Double(120.),
        Input::Double(0.), Input::Null, Input::Null, Input::Null, Input::Null,
        Input::List(&[]), Input::Text("bad"),
    ]), None);
    assert!(crate::free(id));
}

#[test]
fn access_tree_keeps_its_rows_after_events_that_no_frame_follows() {
    let id = super::host::tests::hosted_document(&super::motion_tests::test_document(r#"
        state n = 0
        VStack(spacing: 0) { Text("Public").frame(width: 100, height: 30) }
        on ping() { n = 0 }"#), 1);
    let tree = || query(id, &[
        Input::Text("accessTree"), Input::Bool(false),
        Input::Double(0.), Input::Double(0.), Input::Double(320.), Input::Double(480.),
        Input::Double(0.), Input::Null, Input::Null, Input::Null, Input::Null,
        Input::List(&[]), Input::List(&[]),
    ]).unwrap();
    let ping = || {
        let command = [Input::Int(1), Input::Text("ping"), Input::List(&[])];
        let request = super::stage::packet(b"LPS1LPI1", &[Input::Text("send"), Input::Double(1.), Input::List(&command)]);
        let answer = super::step(id, Some(&request), super::Output::Advance);
        assert_eq!(answer.state, crate::DONE);
        assert!(crate::free(answer.id));
    };
    let first = tree();
    assert_ne!(u32::from_le_bytes(first[0..4].try_into().unwrap()), 0);
    ping();
    ping();
    ping();
    assert_eq!(tree()[0..4], first[0..4]);
    assert!(crate::free(id));
}
