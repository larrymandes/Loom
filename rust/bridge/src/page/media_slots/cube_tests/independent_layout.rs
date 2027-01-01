// Include as a child of media_slots::cube_tests. Independent fixture/reader for simultaneous motion.
use super::{draws, keys, project_corners, Corners, Input, Kind, Matrix};
use super::super::super::{motion_tests::{change, test_page}, queries};

fn reset_slot(id: u64, key: u64) -> (Corners, [f64;4], u8) {
    let kinds = [Input::Int(Kind::Media as i64)];
    let packet = queries::query(id, &[Input::Text("mediaUpdates"), Input::List(&kinds),
        Input::Int(-1), Input::Bool(true), Input::List(&[]), Input::Bool(false), Input::List(&[]), Input::Bool(true)]).unwrap();
    let count = |s: &[u8], i: usize| u32::from_le_bytes(s[i..i+4].try_into().unwrap()) as usize;
    assert_eq!(count(&packet, 12), u32::MAX as usize);
    let mut at = 16;
    for _ in 0..count(&packet, 8) {
        let n = count(&packet, at); let r = &packet[at+4..at+4+n]; at += 4+n;
        if u64::from_le_bytes(r[5..13].try_into().unwrap()) != key { continue; }
        let number = |a| f64::from_le_bytes(r[a..a+8].try_into().unwrap());
        let flags = r[65]; assert_eq!(flags & !(32|64), 0);
        assert_eq!((count(r, 66), count(r, 70)), (0,0));
        let m = if flags & 32 != 0 { Matrix(std::array::from_fn(|j| number(74+j*8))) } else { Matrix::IDENTITY };
        let frame = [25,33,41,49].map(number);
        return (project_corners(frame,m),frame,flags);
    }
    panic!("missing cube side")
}

fn compare(leaf_mods: &str, check_interpolation: bool) {
    let open = |leaf| test_page(&format!(r#"state on = false
        ZStack(alignment: .topLeading) {{
            ZStack(alignment: .topLeading) {{
                {leaf}{leaf_mods}.animation(duration: 0.4, curve: "linear").id("a")
                {leaf}.frame(width: 116, height: 66).id("b")
            }}.frame(width: 220, height: 135).cube(["progress": on ? 0.5 : 0.4, "direction": "right", "settle": true, "box": [23, 18, 123, 80]]).margin(leading: 29, top: 17)
        }}"#));
    let (media, reference) = (open(r#"Media("view")"#), open(r#"Rect().fill("blue")"#));
    let identity = keys(media)[0];
    let mut mid = vec![]; let mut mismatches = vec![];
    for (time,on) in [(0.3,false),(1.,true),(1.1,true),(1.2,true),(1.3,true),(1.5,true)] {
        for id in [media,reference] { change(id,time,on); }
        let (actual,frame,flags) = reset_slot(media,identity);
        let (expected,_) = draws(reference)[0].expect("visible front");
        if on { mid.push(expected); }
        let err = super::super::max_corner_shift(actual,expected);
        eprintln!("cube-side pair t={time:.2} flags={flags} frame={frame:?} top-left actual={:?} expected={:?} max_error={err:.9}",actual[0],expected[0]);
        if err>1e-6 { mismatches.push((time,err)); }
    }
    assert!(crate::free(media) && crate::free(reference));
    if check_interpolation {
        assert!(super::super::max_corner_shift(mid[0],mid[2])>2. && super::super::max_corner_shift(mid[2],*mid.last().unwrap())>2., "independent drawn face never interpolated");
    }
    assert!(mismatches.is_empty(), "actual slot-vs-drawn discrepancies {mismatches:?}");
}

#[test]
fn cube_side_with_interpolating_layout_matches_the_drawn_face() {
    compare(".frame(width: on ? 154 : 94, height: on ? 74 : 52).margin(leading: on ? 39 : 7, top: on ? 19 : 4)", true)
}
#[test]
fn cube_side_with_interpolating_authored_offset_matches_the_drawn_face() {
    compare(".frame(width: 116, height: 66).offset(x: on ? 34 : 0, y: on ? 16 : 0)", false)
}
