use super::{Input, Kind, Matrix, assert_corners_near, project_corners};
use super::super::{Output, PageHandle, find, motion_tests::{change_slot, test_page}, queries, step, with_page_snapshot};
use loom_runtime::display::{Effect, Step};

type Corners = [[f64; 2]; 4];

fn page(direction: &str, media: bool) -> u64 { specimen(direction, media, false, "") }

fn specimen(direction: &str, media: bool, boxed: bool, ancestor: &str) -> u64 {
    let (a, b, window) = if boxed {
        (".frame(width: 141, height: 66).margin(leading: 13, top: 5).anchor(.bottomTrailing)",
         ".frame(width: 129, height: 53).margin(leading: 25, top: 9).anchor(.topLeading)", r#", "box": [16, 8, 151, 60]"#)
    } else { (".frame(width: 200, height: 80)", ".frame(width: 200, height: 80)", "") };
    let source = if media { [r#"Media("a")"#, r#"Media("b")"#] } else { [r#"Rect().fill("blue")"#; 2] };
    test_page(&format!(r#"state progress = 0.0
        ZStack(alignment: .topLeading) {{
            ZStack(alignment: .topLeading) {{
                {}{a}.opacity(0.625).id("a")
                {}{b}.opacity(0.625).id("b")
            }}.frame(width: 200, height: 80).cube(["progress": progress, "direction": "{direction}", "settle": true{window}]).margin(leading: 50, top: 40).id("cube")
        }}.opacity(0.75){ancestor}"#, source[0], source[1]))
}

// Read drawing commands, not the cube geometry/animation helpers used to produce them.
// The renderer may put opacity in a group or fold it directly into the fill color.
fn draws(id: u64) -> [Option<(Corners, f64)>; 2] {
    with_page_snapshot(id, |s| {
        let scene = s.display.drawing().unwrap();
        let mut stack: Vec<(usize, Matrix, f64)> = Vec::new();
        let mut faces = [None; 2];
        for (i, cmd) in scene.commands.iter().enumerate() {
            while stack.last().is_some_and(|g| g.0 <= i) { stack.pop(); }
            match cmd.step {
                Step::Group { effect, end } => {
                    let (m, alpha) = match effect {
                        Effect::Transform(t) => (Matrix([t.a, t.b, 0., 0., t.c, t.d, 0., 0., 0., 0., 1., 0., t.tx, t.ty, 0., 1.]), 1.),
                        Effect::Project { matrix, anchor: [x, y] } => (
                            scene.matrices[matrix as usize].translated(-x, -y, 0.).concat(Matrix::IDENTITY.translated(x, y, 0.)), 1.),
                        Effect::Opacity(by) => (Matrix::IDENTITY, by),
                        _ => continue,
                    };
                    stack.push((end as usize, m, alpha));
                }
                Step::Fill { shell, color } => {
                    let name = s.layout.id(s.session, cmd.element);
                    let Some(index) = ["a", "b"].iter().position(|&id| name == id) else { continue };
                    let (pose, level) = stack.iter().rev().fold((Matrix::IDENTITY, color[3]), |(m, a), &(_, outer, by)| (m.concat(outer), a * by));
                    let f = shell.frame;
                    assert!(faces[index].replace((project_corners([f.x, f.y, f.width, f.height], pose), level)).is_none());
                }
                _ => {}
            }
        }
        faces
    }).unwrap()
}

fn keys(id: u64) -> [u64; 2] {
    let handle = find::<PageHandle>(id).unwrap();
    let mut guard = handle.lock().unwrap();
    let page = &mut guard.as_mut().unwrap().page;
    ["a", "b"].map(|name| {
        let at = page.named_instance(name).unwrap();
        page.snapshot().unwrap().session.instances()[at as usize].identity.0
    })
}

#[derive(Clone, Copy, Debug)]
struct Slot { corners: Corners, opacity: [f64; 2] }

struct Host {
    cursor: i64,
    keys: [u64; 2],
    mounts: [Option<Slot>; 2],
    unsupported: bool,
}

// Apply the host's actual delta packets: a missing record means "unchanged", not "hidden".
// Neither backface culling nor reappearance should release or substitute the mounted player.
impl Host {
    fn new(id: u64) -> Self { Self { cursor: -1, keys: keys(id), mounts: [None; 2], unsupported: false } }

    fn observe(&mut self, id: u64, controls: bool, portable: bool) {
        self.observe_as(id, controls, if controls { "mediaUpdates" } else { "mediaSlots" }, portable)
    }

    fn observe_as(&mut self, id: u64, controls: bool, mode: &str, portable: bool) {
        let kinds = [Input::Int(Kind::Media as i64)];
        let request = [Input::Text(mode), Input::List(&kinds),
            Input::Int(self.cursor), Input::Bool(controls), Input::List(&[]), Input::Bool(false), Input::List(&[]), Input::Bool(true)];
        let b = queries::query(id, &request[..if portable { 8 } else { 7 }]).expect("cube slot query");
        fn count(b: &[u8], at: usize) -> u32 { u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) }
        assert_eq!(count(&b, 12), if self.cursor == -1 { u32::MAX } else { 0 }, "live cube slot released/reset");
        self.cursor = i64::from_le_bytes(b[..8].try_into().unwrap());
        let mut at = 16;
        for _ in 0..count(&b, 8) {
            let end = at + 4 + count(&b, at) as usize;
            let r = &b[at + 4..end];
            at = end;
            assert_ne!(count(r, 0), u32::MAX, "stationary frames in this fixture");
            assert_eq!(r[4], Kind::Media as u8);
            let key = u64::from_le_bytes(r[5..13].try_into().unwrap());
            let i = self.keys.iter().position(|&id| id == key).expect("same native identity");
            let f = |at: usize| f64::from_le_bytes(r[at..at + 8].try_into().unwrap());
            let flags = r[65];
            assert_eq!(flags & !32, u8::from(self.unsupported), "only expected cube/unsupported flags");
            assert_eq!((count(r, 66), count(r, 70)), (0, 0), "fixture has no scrolls, clips or tracks");
            let project = flags & 32 != 0;
            let matrix = if project { Matrix(std::array::from_fn(|j| f(74 + j * 8))) } else { Matrix::IDENTITY };
            let own = 74 + if project { 16 * 8 } else { 0 };
            // Both readers still receive the existing cue identifying this as a cube slot.
            let locals = count(r, own + 16) as usize;
            assert!(r[own + 20..own + 20 + locals].iter().all(|&tag| tag == 0), "unused loop locals are null");
            let leaf = own + 20 + locals;
            let trailer = &r[leaf + 4 + count(r, leaf) as usize..];
            assert_eq!(count(trailer, 8), i as u32, "legacy cube trailer and side index");
            assert!(trailer.len() > 44 && trailer[44] == 7, "authored cube dictionary");
            self.mounts[i] = Some(Slot { corners: project_corners([25, 33, 41, 49].map(f), matrix),
                opacity: [f(own) * f(57), f(own + 8) * f(57)] });
        }
        assert_eq!(at, b.len());
        assert!(self.mounts.iter().all(Option::is_some));
    }
}

fn advance(id: u64, time: f64, progress: Option<f64>) {
    if let Some(p) = progress { change_slot(id, time, Input::Double(p)); }
    else {
        let clock = [b"LPI0".as_slice(), &time.to_le_bytes()].concat();
        assert_eq!(step(id, Some(&clock), Output::Advance).state, crate::DONE);
    }
}

#[test]
fn legacy_cube_answer_is_unposed_even_though_rust_draws_the_turn() {
    // This comparison also runs on the original implementation, before the portable opt-in exists.
    for controls in [false, true] {
        let (media, reference) = (page("right", true), page("right", false));
        let mut host = Host::new(media);
        for (time, p) in [(1., Some(0.5)), (1.1, Some(0.01)), (1.2, Some(0.4)), (2., Some(1.)), (2.125, None)] {
            for id in [media, reference] { advance(id, time, p); }
            host.observe(media, controls, false);
            let twin = draws(reference);
            for slot in host.mounts.map(Option::unwrap) {
                assert_corners_near(slot.corners, project_corners([50., 40., 200., 80.], Matrix::IDENTITY), "legacy unposed frame");
                assert_eq!(slot.opacity, [0.75 * 0.625; 2]);
            }
            if time == 1. {
                for (slot, drawn) in host.mounts.iter().zip(twin) {
                    let (corners, alpha) = drawn.unwrap();
                    assert!((alpha - 0.375).abs() < 1e-6);
                    assert!(super::max_corner_shift(slot.unwrap().corners, corners) > 10.);
                }
            } else if time == 1.1 {
                assert!(twin[0].is_some() && twin[1].is_none());
            } else if time == 2.125 {
                let (corners, alpha) = twin[1].unwrap();
                assert!(alpha > 0.7 * 0.75 && alpha < 0.75);
                assert!(super::max_corner_shift(host.mounts[1].unwrap().corners, corners) > 10.);
            }
        }
        assert!(crate::free(media) && crate::free(reference));
    }
}

#[test]
fn hosted_cube_slots_match_rust_drawn_faces() {
    for direction in ["right", "left"] {
        for mode in ["mediaSlots", "mediaUpdates"] {
            let (media, reference) = (page(direction, true), page(direction, false));
            let mut host = Host::new(media);
            // At 0.01 and 0.99 the far side is back-facing despite positive nominal alpha.
            // At 2.125 the turn and fade are sampled from *different* curves.
            for (time, p, visible) in [
                (0., None, [true, false]), (1., Some(0.5), [true; 2]), (1.1, Some(0.01), [true, false]),
                (1.2, Some(0.99), [false, true]), (1.3, Some(0.4), [true; 2]), (2., Some(1.), [true; 2]),
                (2.125, None, [true; 2]), (2.26, None, [false, true]), (3., Some(0.), [false, true]),
                (3.1, Some(0.2), [true; 2]), (3.5, None, [true; 2]),
            ] {
                for id in [media, reference] { advance(id, time, p); }
                host.observe_as(media, true, mode, true);
                let drawn = draws(reference);
                let label = format!("{direction} {mode} at {time}");
                assert_eq!(drawn.map(|s| s.is_some()), visible, "{label}");
                for (i, (slot, twin)) in host.mounts.iter().zip(drawn).enumerate() {
                    let slot = slot.unwrap();
                    let expected = twin.map_or(0., |(corners, alpha)| {
                        assert_corners_near(slot.corners, corners, &format!("{label} side {i}"));
                        alpha
                    });
                    for level in slot.opacity { assert!((level - expected).abs() < 1e-6, "{label} side {i}: {level} != {expected}"); }
                }
                let incoming = host.mounts[1].unwrap().opacity[1] / 0.75;
                if time == 2. { assert!((incoming - 0.4).abs() < 1e-6, "{label}"); }
                if time == 2.125 { assert!(incoming > 0.7 && incoming < 1., "{label}"); }
                if time >= 3.1 { assert!((incoming - 0.2).abs() < 1e-6, "{label}"); }
            }
            assert!(crate::free(media) && crate::free(reference));
        }
    }
}

#[test]
fn cube_slots_use_the_rendered_pivot_for_unequal_sides_in_an_offset_box() {
    for direction in ["right", "left"] {
        let (media, reference) = (specimen(direction, true, true, ""), specimen(direction, false, true, ""));
        let mut host = Host::new(media);
        for (time, p) in [(1., 0.35), (1.1, 0.7)] {
            for id in [media, reference] { advance(id, time, Some(p)); }
            host.observe(media, true, true);
            for (slot, twin) in host.mounts.iter().zip(draws(reference)) {
                let (corners, alpha) = twin.expect("both sides in view");
                let slot = slot.unwrap();
                assert_corners_near(slot.corners, corners, &format!("{direction} at {p}"));
                assert!(slot.opacity.iter().all(|level| (level - alpha).abs() < 1e-6));
            }
        }
        assert!(crate::free(media) && crate::free(reference));
    }
}

#[test]
fn cube_opt_in_leaves_other_slots_alone_and_does_not_leak_into_legacy_answers() {
    for mode in ["mediaSlots", "mediaUpdates"] {
        let plain = test_page(r#"Media("plain").frame(width: 40, height: 20)"#);
        let kinds = [Input::Int(Kind::Media as i64)];
        let ask = |mode: &'static str, controls: bool, extra: Option<Input<'_>>| {
            let mut query = vec![Input::Text(mode), Input::List(&kinds), Input::Int(-1),
                Input::Bool(controls), Input::List(&[]), Input::Bool(false), Input::List(&[])];
            query.extend(extra);
            queries::query(plain, &query)
        };
        let before = ask(mode, true, None).unwrap();
        let after = ask(mode, true, Some(Input::Bool(true))).unwrap();
        assert_eq!(&before[8..], &after[8..], "non-cube answer other than cursor");
        assert!(ask(mode, true, Some(Input::Int(1))).is_none());
        assert!(ask(mode, false, None).is_some());
        assert!(ask(mode, false, Some(Input::Bool(true))).is_none());
        assert!(ask("movingMedia", true, Some(Input::Bool(true))).is_none());
        assert!(crate::free(plain));

        let id = page("left", true);
        advance(id, 1., Some(0.5));
        let mut host = Host::new(id);
        host.observe_as(id, true, mode, false);
        let legacy = host.mounts.map(Option::unwrap);
        host.observe_as(id, true, mode, true);
        for (old, new) in legacy.iter().zip(host.mounts.map(Option::unwrap)) {
            assert!(super::max_corner_shift(old.corners, new.corners) > 10.);
            assert_ne!(old.opacity, new.opacity);
        }
        host.observe_as(id, true, mode, false);
        for (old, again) in legacy.iter().zip(host.mounts.map(Option::unwrap)) {
            assert_eq!(old.opacity, again.opacity);
            assert_corners_near(again.corners, old.corners, "legacy stream after opting out");
        }
        assert!(crate::free(id));
    }
}

#[test]
fn an_unrelated_unsupported_effect_does_not_restore_the_unposed_cube() {
    let (media, reference) = (specimen("left", true, false, ".blur(1).rotation(7).anchor(.topLeading)"), specimen("left", false, false, ".blur(1).rotation(7).anchor(.topLeading)"));
    let mut host = Host::new(media);
    host.unsupported = true;
    for (time, p) in [(1., 0.01), (1.1, 0.5), (1.2, 0.99), (1.3, 0.5)] {
        for id in [media, reference] { advance(id, time, Some(p)); }
        host.observe(media, true, true);
        let drawn = draws(reference);
        assert_eq!(drawn.map(|s| s.is_some()), [p < 0.99, p > 0.01]);
        for (slot, twin) in host.mounts.iter().zip(drawn) {
            let slot = slot.unwrap();
            let level = twin.map_or(0., |(corners, alpha)| { assert_corners_near(slot.corners, corners, "ancestor blur and rotation"); alpha });
            assert!(slot.opacity.iter().all(|alpha| (level - alpha).abs() < 1e-6));
        }
    }
    assert!(crate::free(media) && crate::free(reference));
}

#[test]
fn keyed_story_pages_with_stage_offset_match_under_an_outer_turn() {
    // The viewer puts the drag offset on each keyed Media, not on its cube container.
    let open = |leaf| test_page(&format!(r#"state progress = 0.0
        state stageY = 17
        ZStack(alignment: .topLeading) {{
            ZStack(alignment: .topLeading) {{
                for name in ["a", "b"] key name {{
                    {leaf}.frame(width: 320, height: 190).offset(y: stageY).backface(false).id(name)
                }}
            }}.frame(width: 320, height: 190).cube(["progress": progress, "direction": "right", "settle": true, "box": [47, 19, 151, 148]])
        }}.frame(width: 350, height: 230).rotation(7).anchor(.topLeading)"#));
    let (media, reference) = (open("Media(name)"), open(r#"Rect().fill("blue")"#));
    let mut host = Host::new(media);
    for (time, p) in [(1., 0.35), (1.1, 0.65)] {
        for id in [media, reference] { advance(id, time, Some(p)); }
        host.observe(media, true, true);
        for (slot, twin) in host.mounts.iter().zip(draws(reference)) {
            let (corners, alpha) = twin.expect("two sides of the story");
            let slot = slot.unwrap();
            assert_corners_near(slot.corners, corners, "keyed stage offset and outer rotation");
            assert!(slot.opacity.iter().all(|level| (level - alpha).abs() < 1e-6));
        }
    }
    assert!(crate::free(media) && crate::free(reference));
}

mod independent_layout;
