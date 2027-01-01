#[cfg(test)]
mod bare_fill_tests;
#[cfg(test)]
mod keep_tests;
#[cfg(test)]
mod linear_tests;
mod body;
mod keep;
mod presented;
mod dragged_row;
pub(super) mod camera_view;
pub(super) mod game_art;
pub(crate) mod sprite;
pub(crate) mod physics;
use super::mask::MaskOperand;
use super::affine::Affine;
use super::effects::{Cap, Corners, Effects, key, Join, MaskKind, Mixing, Shades, Shape};
use super::loops::LoopPart;
use keep::Place;
use super::motion::{FRAME, kept_edge, Radii, Shown, ShownShadow, Stage, Tone, Turn};
use super::list::{Grid, MAX_DEPTH, MAX_LAYERS, Op, Reach, crossing, empty};
use super::defaults::Named;
use super::paint::Paint;
use super::remembered::{Remembered, View, locked};
use super::row_flight::{MovingButton, RowLabel};
use super::update::Scrolled;
use super::theme::{Ink, Rgba};
use super::shader::{EffectFrames, SceneShader, ShaderClock, ShaderFrame};
use super::wallpaper::{Pattern, Pixels, Turns};
use crate::hashing::Map;
use crate::identity::InstanceId;
use crate::layout::box_model::Size;
use crate::layout::page::PageLayout;
use crate::layout::style::{Align, flag};
use crate::layout::tree::{Kind, NIL, bit};
use loom_motion::scroll_bend::{BAND, profile};
use loom_motion::transforms::Matrix;
use loom_vectors::geometry::{Rect, contour};
use crate::model::{Frame, TableRange};
use std::fmt::Write;
use std::sync::Arc;

const STILL: f64 = 0.3;
pub(super) const UNSEEN: f64 = 0.001;
const EARLY: f64 = 0.004;
const CULL_MARGIN: f64 = 60.0;
const PIXEL_TOLERANCE: f64 = 1. / 256.;

pub fn next_frame(shown_at: f64, wake: f64) -> f64 {
    shown_at + if wake > FRAME { wake } else { wake.min(FRAME - EARLY) }
}

fn widened_clip(frame: Frame, margin: f64) -> Frame {
    Frame {
        x: frame.x - margin,
        y: frame.y - margin,
        width: frame.width + 2.0 * margin,
        height: frame.height + 2.0 * margin,
    }
}

fn shadow_source(clip: Frame, [dx, dy]: [f64; 2], radius: f64) -> Frame {
    let reach = |offset: f64| (3. * radius + offset).clamp(0., CULL_MARGIN);
    let (left, top) = (reach(dx), reach(dy));
    Frame {
        x: clip.x - left,
        y: clip.y - top,
        width: clip.width + left + reach(-dx),
        height: clip.height + top + reach(-dy),
    }
}

fn seen_in_bend(clip: Frame, view: Frame) -> Frame {
    let edge = view.y + view.height - BAND;
    if empty(clip) || clip.y + clip.height <= edge {
        return clip;
    }
    Frame { height: edge + profile().length - clip.y, ..clip }
}

fn overlaps(a: Frame, b: Frame) -> bool {
    a.x.max(b.x) < (a.x + a.width).min(b.x + b.width)
        && a.y.max(b.y) < (a.y + a.height).min(b.y + b.height)
}

fn ink_outside_clip(inked: Frame, clip: Frame, spread: f64, reached: bool) -> bool {
    if spread == 0. { !reached } else { !overlaps(inked, clip) }
}

fn touches_margin(a: Frame, b: Frame, margin: f64) -> bool {
    !empty(b)
        && a.x - margin <= b.x + b.width
        && a.x + a.width + margin >= b.x
        && a.y - margin <= b.y + b.height
        && a.y + a.height + margin >= b.y
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shell {
    pub frame: Frame,
    pub radii: [f64; 4],
    pub smooth: bool,
}

impl Shell {
    pub(super) fn new(kind: Kind, frame: Frame, corners: Radii) -> Self {
        let Radii { values, smooth } = corners;
        let radii = if values == [0.0; 4] {
            [crate::controls::field_display::default_radius(kind, frame); 4]
        } else {
            values
        };
        Self { frame, radii, smooth }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientShape {
    Linear { angle: f64 },
    Radial { center: [f64; 2], radius: [f64; 2] },
    Conic { center: [f64; 2], angle: f64 },
}

#[derive(Clone)]
pub enum Playing {
    Particles(Arc<super::ParticleLoop>),
    Shimmer(super::ShimmerLoop),
    Leaf(Arc<super::LeafLoop>),
    Voice(Arc<super::VoiceLoop>),
    Wave(Arc<super::WaveLoop>),
    Line(Arc<super::LineLoop>),
    Chart(Arc<super::ChartLight>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneGradient {
    pub shape: GradientShape,
    pub stops: TableRange,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stroke {
    pub width: f64,
    pub color: Rgba,
    pub dash: TableRange,
    pub phase: f64,
    pub trim: Option<[f64; 2]>,
    pub cap: Cap,
    pub join: Join,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    Transform(Affine),
    Project { matrix: u32, anchor: [f64; 2] },
    AlphaFilter(u32),
    Replicate { copies: super::Replicas, frame: Frame },
    Replica { transform: Affine, opacity: f64 },
    Composite(Frame),
    Capture(Frame),
    Mix(Mixing),
    Opacity(f64),
    Blur(f64),
    Shader { shell: Shell, shader: u32 },
    Shadow { offset: [f64; 2], radius: f64, color: Rgba },
    Clip(Shell),
    Viewport(Shell),
    Mask { kind: MaskKind, bounds: Frame, stencil: u32, operand: u32 },
    TextReveal { frame: Frame, reveal: super::TextReveal },
}

impl Effect {
    pub fn is_look(&self) -> bool {
        matches!(self, Self::Project { .. } | Self::Mix(_) | Self::AlphaFilter(_) | Self::Opacity(_) | Self::Blur(_) | Self::Shader { .. } | Self::Shadow { .. } | Self::Mask { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Shadow { shell: Shell, offset: [f64; 2], radius: f64, color: Rgba },
    Fill { shell: Shell, color: Rgba },
    Shade { shell: Shell, gradient: u32 },
    Border { shell: Shell, stroke: Stroke },
    Path { path:u32, frame: Frame, fits: bool, fill: Option<Rgba>, even_odd: bool, stroke: Option<Stroke> },
    Backdrop { shell: Shell, filter: super::BackdropFilter },
    Shader { shell: Shell, shader: u32 },
    Pixels { shell: Shell, picture: u32, frame: Frame },
    Pattern { shell: Shell, pattern: u32, frame: Frame },
    Content(Op),
    Letters { text: u32, copy: u8, frame: Frame, color: Rgba, align: Align },
    Dust { specks: TableRange, frame: Frame, opacity: f64 },
    RowLabel { label: u32, frame: Frame },
    Spark { art: Option<u32>, spot: [f64; 2], scale: f64, side: f64, tint: Option<Rgba>, color: Rgba },
    Control { kind: Kind, frame: Frame },
    Group { effect: Effect, end: u32 },
}

impl Step {
    pub(super) fn is_layer(&self) -> bool {
        match self {
            Self::Group { effect: Effect::Viewport(_), .. } => false,
            Self::Group { effect: Effect::Clip(shell), .. } => shell.radii != [0.; 4],
            Self::Group { effect: Effect::Transform(t), .. } => t.b != 0. || t.c != 0. || t.a != t.d || t.a <= 0.,
            Self::Group { .. } => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Command {
    pub element: u32,
    pub instance: u32,
    pub step: Step,
}

// Two views may share time, but each shows its own frames.
struct ShaderPlayback {
    shared: Option<Arc<str>>,
    time: ShaderClock,
    frames: Option<Arc<EffectFrames>>,
}

struct PointerBox {
    frame: Frame,
    inverse: Affine,
}

impl PointerBox {
    fn local(&self, point: Option<[f64; 2]>) -> Option<[f64; 2]> {
        let [x, y] = point?;
        let back = self.inverse;
        let frame = self.frame;
        let local = [
            back.a * x + back.c * y + back.tx - frame.x,
            back.b * x + back.d * y + back.ty - frame.y,
        ];
        ((0.0..frame.width).contains(&local[0]) && (0.0..frame.height).contains(&local[1]))
            .then_some(local)
    }
}

struct PiePointer {
    bounds: PointerBox,
    layout: loom_charts::PieLayout,
    sectors: Vec<loom_charts::Sector>,
    follows: bool,
    moving: bool,
}

impl PiePointer {
    fn local(&self, point: Option<[f64; 2]>) -> Option<[f64; 2]> {
        self.bounds.local(point)
    }

    fn place(&self, point: Option<[f64; 2]>) -> Option<usize> {
        let [x, y] = self.local(point)?;
        self.layout.place_at(loom_charts::Point { x, y }, &self.sectors)
    }

    fn changed(&self, previous: Option<[f64; 2]>, point: Option<[f64; 2]>) -> bool {
        if self.local(previous) == self.local(point) {
            return false;
        }
        if !self.follows || self.moving {
            return true;
        }
        self.place(previous) != self.place(point)
    }
}

impl Turn {
    fn around(self, center: [f64; 2]) -> Affine {
        let turned = Affine::moved(-center[0], -center[1]).then(Affine::turned(self.angle.to_radians()));
        let scaled = turned.then(Affine::scaled(self.scale[0], self.scale[1]));
        scaled.then(Affine::moved(center[0] + self.offset[0], center[1] + self.offset[1]))
    }
}

#[derive(Clone)]
pub struct PictureTurn {
    pub composed: f64,
    track: super::keyframes::Playing,
    turn: Turn,
    pivot: [f64; 2],
    clock: f64,
}

impl PictureTurn {
    pub fn sample(&self, time: f64) -> Option<Affine> {
        let progress = self.track.progress(time - self.clock)?;
        self.placed(|channel, _| self.track.value(channel, progress))
    }

    pub fn opacity(&self, time: f64) -> f64 {
        let value = self.track.progress(time - self.clock).and_then(|progress| self.track.value(super::keyframes::Channel::Opacity, progress));
        value.map_or(1., |value| value.clamp(0., 1.))
    }

    pub fn ends(&self) -> Option<[Affine; 2]> {
        let end = |of: fn(f64, f64) -> f64| self.placed(|_, values| values.iter().copied().reduce(of));
        Some([end(f64::min)?, end(f64::max)?])
    }

    fn placed(&self, value: impl Fn(super::keyframes::Channel, &[f64]) -> Option<f64>) -> Option<Affine> {
        use super::keyframes::Channel;
        let mut turn = self.turn;
        for (channel, values, _) in self.track.source.tracks() {
            let value = value(channel, values)?;
            match channel {
                Channel::Rotation => turn.angle = value,
                Channel::Scale => turn.scale = [value; 2],
                Channel::ScaleX => turn.scale[0] = value,
                Channel::ScaleY => turn.scale[1] = value,
                Channel::Opacity => {}
                _ => return None,
            }
        }
        Some(turn.around(self.pivot))
    }
}

struct PinGroup {
    parent: Option<u32>,
    motion: Option<(super::PinBounds, f64)>,
    fixed: bool,
}

#[derive(Default)]
pub struct Scene {
    pub session_id: u64,
    pub exits: super::ExitGroups,
    pub(super) swaps: super::Swaps,
    pub commands: Vec<Command>,
    pin_groups: Vec<(usize, PinGroup)>,
    pub lifted: Option<usize>,
    pub airborne: usize,
    airborne_poses: Vec<(u32, Option<(InstanceId, body::Container)>, Affine)>,
    pub entering_media: Vec<Command>,
    pub front: usize,
    pub masks: Vec<MaskOperand>,
    pub mask_bands: Vec<(u32, super::MaskBand)>,
    pub masked_at: f64,
    pub reveals: Vec<(u32, super::TextReveal)>,
    moving_masks: Vec<u32>,
    pub filters: Vec<super::Morphology>,
    pub matrices: Vec<loom_motion::transforms::Matrix>,
    flat_matrices: Vec<Affine>,
    sprite_notes: Vec<sprite::Note>,
    sprites: Map<InstanceId,sprite::Track>,
    pub sprite_images: Map<u32, (Arc<str>, Frame)>,
    pub map_images: Map<u32, game_art::images::MapImages>,
    simulations: Arc<std::sync::Mutex<physics::Simulations>>,
    game: game_art::GameQueries,
    game_pictures: game_art::pictures::Pictures,
    turn_origins: Vec<(usize, [f64; 2])>,
    bends: bool,
    loops: Vec<(usize, super::Loop, [f64; 2])>,
    pub(super) scrubbers: Map<u32, super::linear_bar::Scrubber>,
    pub(super) icons: Map<u32, Vec<super::PlacedIcon>>,
    pub paths: Vec<super::PathSource>,
    pub(super) traces: super::outline::Traces,
    pub glass_groups: Vec<(TableRange, f64)>,
    pub glass_group_hosts: Vec<(u32, Frame)>,
    pub glass:Vec<(TableRange,super::GlassStyle)>,
    pub projected_backdrops: Vec<u32>,
    pub tabs: Vec<super::TabLook>,
    pub raised_switches: Vec<super::SwitchLook>,
    pub tab_parts: super::TabParts,
    pub gradients: Vec<SceneGradient>,
    pub viewport_gradients: Vec<(u32, usize)>,
    pub stops: Vec<(f64, Rgba)>,
    pub pixels: Vec<Arc<Pixels>>,
    pub patterns: Vec<Pattern>,
    pub arts: Vec<Arc<str>>,
    pub row_labels: Vec<RowLabel>,
    pub letters: Vec<Arc<str>>,
    pub shaders: Vec<SceneShader>,
    pub(crate) passive_shader_clock: bool,
    pub listed: usize,
    pub fill_draws: std::sync::atomic::AtomicU64,
    pub(super) turns: Map<InstanceId, Turns>,
    spinners: Remembered<super::spinner::Spinner>,
    shimmers: Remembered<loom_motion::policy::PausedLoop>,
    pub(super) spaced: Remembered<super::space::Sampled>,
    rings: Remembered<super::infinite::Motion>,
    pub(super) strips: Remembered<super::segments::Strip>,
    pub(super) pies: Remembered<super::pie::Motion>,
    pie_pointers: Vec<PiePointer>,
    tilt_pointers: Vec<PointerBox>,
    tilt_refs: Vec<u32>,
    tilt_named_boxes: Vec<(u32, PointerBox)>,
    has_scene3d: bool,
    waves: Remembered<Box<super::glass_wave::Motion>>,
    voices: Remembered<Arc<std::sync::Mutex<super::voice_blob::Motion>>>,
    code_digits: Remembered<super::code_digits::CodeDigits>,
    token_fields: Remembered<super::token_field::TokenMemory>,
    search_fields: Remembered<super::search_field::SearchMemory>,
    voice_serial: u64,
    waves_shown: Vec<(u32, u64)>,
    pub waves_leaving: Vec<super::LeavingWave>,
    timer_wall: Option<f64>,
    timer_wall_override: Option<f64>,
    pub(crate) presented_roots: Option<Vec<InstanceId>>,
    pub(crate) timer_events: Vec<super::fire_timer::TimerEvent>,
    timers: Remembered<super::fire_timer::Motion>,
    meters: Remembered<super::radial::Motion>,
    pickers: Remembered<super::color_picker::Picker>,
    bars: Remembered<super::linear_bar::Motion>,
    checkmarks: Map<InstanceId, super::checkmark::Checkmark>,
    toggle_positions: Map<InstanceId, super::toggle::Position>,
    held_switch: Option<(InstanceId, Option<(bool, f64)>)>,
    chosen_switches: Vec<(InstanceId, bool)>,
    has_other_switches: bool,
    clocks: Remembered<ShaderPlayback>,
    named_clocks: Map<Arc<str>, ShaderClock>,
    emissions: Remembered<super::sparks::Emission>,
    pub specks: Vec<super::Speck>,
    dusts: Map<InstanceId, super::media_dust::Fade>,
    dust_clock: super::media_dust::Clock,
    pub dashes: Vec<f64>,
    pub missing: Vec<(u32, u16)>,
    /// Views whose backdrop bends. Without a window they draw nothing.
    pub bent_backdrops: Vec<u32>,
    pub guarded: bool,
    pub shows_secret: bool,
    guarded_before: bool,
    pub(crate) focused_field_seen: bool,
    pub(crate) field_wake: Option<f64>,
    reduced_transparency: bool,
    glass_tints: super::GlassTints,
    pub wake: Option<f64>,
    paint_wake: Option<f64>,
    paint_only: bool,
    pub cleanup: Option<f64>,
    turns_at: Option<f64>,
    fins: Vec<super::spinner::Fins>,
    arcs: Vec<(usize, super::Endless)>,
    dust_loops: Vec<(usize, super::DustLoop)>,
    picture_turns: Vec<(usize, PictureTurn)>,
    fade_turns: Vec<(usize, super::FadeTurn)>,
    scrollers: Vec<(usize, super::ScrollerFade)>,
    playing: Vec<(usize, usize, Playing)>,
    composed: f64,
    pub(crate) clock: f64,
    pub(super) native_loops: bool,
    pub(super) raises_thumbs: bool,
    pure: std::ops::Range<usize>,
    due: f64,
    drawn: f64,
    is_paced: bool,
    still_since: f64,
    pub(crate) hscrolls: Vec<u32>,
    order: Vec<u32>,
    open: Vec<u32>,
    depth: usize,
    overflow: bool,
    shown: Option<([u64; 5], Size, Grid, Option<([bool; 7], super::PauseLoops)>)>,
    seen: Vec<keep::SceneSeen>,
    last: keep::WrittenScene,
    breaks: usize,
    kept: usize,
    kept_ranges: Vec<super::KeptRange>,
    renumbered: bool,
    keeps: bool,
    records: bool,
    changing_width: bool,
    pub resting_rows: usize,
    pub replayed_rows: usize,
    retained_rows: usize,
    windows: Map<u32, keep::ClippedRows>,
    rolling: Option<(u32, f64)>,
    coverage: Option<(std::ops::Range<usize>, Frame)>,
    settling_rows: usize,
    last_spinner: usize,
    pictures: usize,
    theme_gen: u64,
    turn: u64,
    scrolls_since: u64,
    #[cfg(test)]
    pub(crate) skip_keep: bool,
    #[cfg(test)]
    visited: Vec<u32>,
    #[cfg(test)]
    pub(crate) skip_fast_replica: bool,
}

impl super::Display {
    pub fn request_animation_frame(&mut self) {
        if let Some(scene) = self.drawing_mut() && scene.next_wake().is_some() {
            scene.due = scene.drawn;
        }
    }

    pub fn wake_for_every_frame(&mut self) {
        if let Some(scene) = self.drawing_mut() && scene.is_paced {
            scene.wake = scene.wake.map(|wake| wake.min(FRAME));
            scene.due = scene.drawn;
        }
    }
}

impl Scene {
    fn remember_living(&mut self, page: &PageLayout) {
        let lives = |view| page.has(view);
        self.spinners.begin(lives);
        self.shimmers.begin(lives);
        self.spaced.begin(lives);
        self.rings.begin(lives);
        self.strips.begin(lives);
        self.pies.begin(lives);
        self.waves.begin(lives);
        self.voices.begin(lives);
        self.code_digits.begin(lives);
        self.token_fields.begin(lives);
        self.search_fields.begin(lives);
        self.timers.begin(lives);
        self.meters.begin(lives);
        self.pickers.begin(lives);
        self.bars.begin_with(lives, super::linear_bar::Motion::keep_playback);
        self.emissions.begin_with(|view| lives(view) && page.draws_particles(view.element), super::sparks::Emission::unseen);
        self.clocks.begin_checked(|view, drawn, clock| {
            // A drawn view can move to another element. A view that stays can lose its effect.
            if !lives(view) { return drawn; }
            page.effects.get(&view.element).and_then(|fx| fx.shader())
                .is_some_and(|shader| shader.is_effect() == clock.frames.is_some())
        });
        if self.named_clocks.len() > 2 {
            let live: std::collections::HashSet<&str> = self
                .clocks
                .iter()
                .filter_map(|clock| clock.shared.as_deref())
                .collect();
            self.named_clocks.retain(|name, _| live.contains(name.as_ref()));
        } else if !self.named_clocks.is_empty() {
            self.named_clocks.retain(|name, _| self.clocks.iter().any(|clock| clock.shared.as_ref() == Some(name)));
        }
    }

    pub fn effect_clock_count(&self) -> usize {
        self.clocks.iter().filter(|clock| clock.frames.is_some()).count()
    }

    pub fn effect_frames(&self, page: &PageLayout, element: u32) -> Option<&Arc<EffectFrames>> {
        if !page.layout.tree.is_live(element) { return None; }
        self.clocks.get_drawn(page.identity(element))?.frames.as_ref()
    }

    pub(crate) fn shown_shader_frames(&self, id: InstanceId) -> u64 {
        self.clocks.get(id).and_then(|clock| clock.frames.as_ref()).map_or(0, |frames| frames.shown())
    }

    pub(crate) fn draws_emitters(&self) -> bool { self.emissions.drawn().next().is_some() }

    pub fn has_particles(&self, page: &PageLayout, element: u32) -> bool {
        let id = page.view(element).id;
        self.dusts.contains_key(&id) || self.emissions.get(id).is_some()
    }

    pub fn particle_textures<'a>(&self, page: &'a PageLayout, element: u32) -> Option<(bool, Vec<(&'a str, f64)>)> {
        let emitter = page.effects.get(&element)?.emitter()?;
        Some((emitter.additive, emitter.textures()))
    }

    pub fn particles(&self, page: &PageLayout, element: u32) -> Option<(usize, usize, Vec<[f64; 9]>)> {
        let base = page.theme.color(page.paints.get(element as usize)?.foreground, "white");
        let emission = self.emissions.get(page.view(element).id)?;
        let mut sparks = Vec::new();
        emission.flow.emit(base, emission.now, |spark| {
            let [x, y] = spark.spot;
            let [r, g, b, a] = spark.color;
            sparks.push([spark.cell as f64, x, y, spark.scale, spark.turn, r, g, b, a]);
            true
        });
        let (runs, sources) = emission.flow.remembered();
        Some((runs, sources, sparks))
    }

    pub(crate) fn repaint_due(&self, shown: f64, now: f64, frames: bool) -> bool {
        self.next(shown, false).is_some_and(|due| now >= due)
            || frames && now > shown && self.next_wake().is_some_and(|wake| wake <= FRAME)
    }

    pub(super) fn combined_wake(&self) -> Option<f64> {
        self.wake.into_iter().chain(self.paint_wake).reduce(f64::min)
    }

    pub(crate) fn only_repaints(&self) -> bool {
        self.paint_only && self.cleanup.is_none() && self.field_wake.is_none()
            && self.picture_turns.is_empty() && self.fade_turns.is_empty()
    }

    pub fn next_wake(&self) -> Option<f64> {
        self.frame_wake().into_iter().chain(self.field_wake).reduce(f64::min)
    }

    pub fn frame_wake(&self) -> Option<f64> {
        self.wake.into_iter().chain(self.turns_at).reduce(f64::min)
    }

    pub(crate) fn next(&self, shown_at: f64, turns: bool) -> Option<f64> {
        if turns { self.wake } else { self.next_wake() }.map(|wake| next_frame(shown_at, wake))
            .into_iter().chain(self.cleanup).reduce(f64::min)
    }

    pub fn glass_children(&self, tree: &crate::layout::tree::Tree, owner: u32, surface_end: usize) -> Option<usize> {
        let (mut reach, mut content) = (0, None);
        for (index, command) in self.commands.iter().enumerate().skip(surface_end) {
            let mut element = command.element;
            while element != NIL && element != owner { element = tree.nodes.get(element as usize)?.parent; }
            if element == NIL { break; }
            if let Step::Group { end, .. } = command.step { reach = reach.max(end as usize); }
            if command.element != owner { content = Some(reach.max(index + 1)); }
        }
        content
    }

    pub fn hosted_glass_group(&self, session: &crate::session::Session<'_>, page: &PageLayout, at: usize, glass: &super::GlassStyle) -> Option<usize> {
        use super::paint::key as paint;
        use crate::model::Value;
        const PRESS_COLOR: u16 = 59;
        const RASTERIZE: u16 = 113;
        const HOVER_COLOR: u16 = 115;
        const PAGER: u16 = 192;
        const ROW_PIN: u16 = 292;
        if self.glass_groups.is_empty() || glass.baked || glass.clip { return None; }
        let end = self.glass_groups.partition_point(|(range, _)| range.start as usize <= at);
        let index = self.glass_groups[..end].iter().rposition(|(range, _)| at < (range.start + range.count) as usize)?;
        let owner = self.glass_group_hosts.get(index)?.0;
        let instance = self.commands.get(at)?.instance;
        let mut next = instance;
        while next != owner {
            let item = session.instances().get(next as usize)?;
            match Kind::from_code(item.kind)? {
                Kind::List | Kind::HList | Kind::Scroll | Kind::HScroll | Kind::Particles => return None,
                Kind::Rect | Kind::Circle | Kind::Image | Kind::Svg | Kind::Divider if next != instance => return None,
                _ => {}
            }
            for p in item.properties.slice(session.properties())? {
                if p.action.is_some() || p.value == Value::Null { continue; }
                let blocked = match p.key {
                    paint::BACKGROUND | PRESS_COLOR | HOVER_COLOR | key::CORNERS | key::GRADIENT | key::SHADOW_STYLE | key::ROTATION_3D |
                    key::MASK | key::PATH_DATA | key::PARTICLES | key::REPLICATE | key::TRANSFORM | key::ANCHOR |
                    key::BLEND | key::STROKE | key::DASH | key::BORDER_SIDES | RASTERIZE | key::SHADER | key::PHYSICS |
                    key::BODY | key::CUBE | ROW_PIN | key::SCROLL_PATH => true,
                    key::KEYFRAMES => page.effects.get(&page.element(next as usize)?)
                        .and_then(|fx| fx.motions.as_ref()?.keyframes.as_ref()).is_some(),
                    paint::BORDER_WIDTH | key::SHADOW | paint::ROTATION | key::BLUR => session.values().double(p.value) != Some(0.),
                    paint::OPACITY | paint::SCALE | paint::SCALE_X | paint::SCALE_Y => session.values().double(p.value) != Some(1.),
                    paint::CLIP | key::MASK_CONTENT | paint::ABOVE_NATIVES | paint::BELOW_NATIVES | PAGER => session.values().truth(p.value).ok()?,
                    key::BACKDROP => {
                        let fields = super::effects::Fields { values: session.values(), record: p.value };
                        let on = |key| fields.find(key).ok().flatten().and_then(|v| fields.values.truth(v).ok()).unwrap_or(false);
                        let interactive = on("interactive");
                        if next == instance {
                            interactive && self.glass_groups[index].1 == 0.
                        } else {
                            !matches!(fields.input("material").ok()?.text(), Some("glass")) || interactive || on("clip")
                        }
                    }
                    _ => false,
                };
                if blocked { return None; }
            }
            next = item.parent?;
        }
        Some(index)
    }

    pub fn wave(&self, instance: u32) -> Option<&super::glass_wave::Sample> {
        self.waves.drawn().find(|wave| wave.instance == instance).map(|wave| &wave.sample)
    }

    pub fn shown_code_cells(&self, session: &crate::session::Session<'_>, instance: u32, time: f64) -> Option<Vec<u8>> {
        if !time.is_finite() || crate::controls::field_capture::protected_ancestor(session, instance as usize) || crate::access::is_secret(session, instance).ok()? {
            return None;
        }
        let field = self.code_digits.drawn().find(|field| field.instance == instance)?;
        Some((0..usize::from(field.sample.count)).map(|cell| {
            field.cells.digits(cell, time).into_iter().find(|digit| digit.pose.opacity == 1.).map_or(u8::MAX, |digit| digit.digit)
        }).collect())
    }

    pub fn is_shielded(&self) -> bool {
        self.guarded || self.shows_secret
    }

    pub fn code_field(&self, instance: u32) -> Option<&super::code_digits::CodeFieldSample> {
        self.code_digits.drawn().find(|digits| digits.instance == instance).map(|digits| &digits.sample)
    }

    pub fn token_field(&self, instance: u32) -> Option<&super::TokenFieldSample> {
        self.token_fields.drawn().find(|field| field.instance == instance).map(|field| &field.sample)
    }

    pub fn search_field(&self, instance: u32) -> Option<&super::SearchFieldSample> {
        self.search_fields.drawn().find(|field| field.instance == instance).map(|field| &field.sample)
    }

    pub(crate) fn switches(
        &mut self,
        held: Option<(InstanceId, Option<(bool, f64)>)>,
        chosen: impl Iterator<Item = (InstanceId, bool)> + Clone,
    ) -> bool {
        if self.held_switch == held && chosen.clone().eq(self.chosen_switches.iter().copied()) {
            return false;
        }
        let only_drags = self.held_switch.map(|held| held.0) == held.map(|held| held.0) && chosen.clone().eq(self.chosen_switches.iter().copied());
        self.has_other_switches |= !only_drags;
        self.held_switch = held;
        self.chosen_switches.clear();
        self.chosen_switches.extend(chosen);
        true
    }

    pub(crate) fn touch_color(&mut self, id: InstanceId, frame: Frame, touch: crate::controls::pickers::ColorTouch) -> Option<u32> {
        self.pickers.get_mut(id)?.touch(frame, touch)
    }

    pub(crate) fn preview_bar(&mut self, id: InstanceId, fraction: Option<f64>) -> bool {
        self.bars.get_mut(id).is_some_and(|bar| bar.preview(fraction))
    }

    pub fn linear_bar(&self, id: InstanceId) -> Option<(loom_motion::LinearParts, &[loom_motion::Rect], Option<f64>)> {
        if !self.bars.is_drawn(id) { return None; }
        let bar = self.bars.get(id)?;
        Some((bar.shown?, &bar.ranges, bar.wait))
    }

    pub fn voice_playback(&self, id: InstanceId) -> Option<super::VoicePlayback> {
        locked(self.voices.get(id)?).playback()
    }

    fn keep_switches(&mut self) {
        let kept = &self.kept_ranges;
        let sorted = kept.len() >= 8
            && kept.windows(2).all(|w| w[0].before.checked_add(w[0].count).is_some_and(|end| end <= w[1].before));
        self.toggle_positions.retain(|_, position| {
            if std::mem::take(&mut position.drawn) {
                return true;
            }
            let range = if sorted {
                let at = kept.partition_point(|range| range.before <= position.command);
                at.checked_sub(1)
                    .and_then(|i| kept.get(i))
                    .filter(|range| position.command < range.before + range.count)
            } else {
                kept.iter().find(|range| (range.before..range.before + range.count).contains(&position.command))
            };
            position.command = range.map_or(0, |range| position.command - range.before + range.first);
            range.is_some()
        });
    }

    pub(crate) fn cancel_switch(&mut self) {
        if let Some((id, _)) = self.held_switch
            && let Some(position) = self.toggle_positions.get_mut(&id)
        {
            position.cancelled = true;
        }
    }

    pub fn switch_pose(&self, id: InstanceId) -> Option<(bool, bool, bool, f64)> {
        self.toggle_positions.get(&id)?.native
    }

    pub fn checkmark_pose(&self, id: InstanceId) -> Option<[f64; 2]> {
        self.checkmarks.get(&id).filter(|p| p.drawn).map(|p| p.pose)
    }

    pub fn swaps(&self) -> &[super::Swap] {
        &self.swaps.table
    }

    fn follow_leaving_waves(&mut self, now: f64) {
        for id in self.exits.waves.drain(..) {
            if let Some(voice) = self.voices.keep_undrawn(InstanceId(id)) {
                let paths = locked(voice).leave(now, &mut self.traces, &mut self.paths);
                self.waves_leaving.push(super::LeavingWave { id, paths });
            }
        }
    }

    fn has_saved_row(&self, page: &PageLayout, mut e: u32) -> bool {
        let tree = &page.layout.tree;
        if !matches!(tree.children(e), [child] if tree.n(*child).kind.transparent()) {
            return false;
        }
        for _ in 0..MAX_DEPTH {
            let index = page.reaches[e as usize].scene_seen;
            if self.last.seen.get(index as usize).is_some_and(|seen| seen.element == e) {
                return true;
            }
            if !tree.n(e).kind.transparent() {
                break;
            }
            let [child] = tree.children(e) else { break };
            e = *child;
        }
        false
    }

    fn is_layered(&self, element: u32, first: usize) -> bool {
        self.open.iter().filter_map(|&at| self.commands.get(at as usize)).any(|command| command.step.is_layer())
            || self.commands[first..].iter().any(|command| command.element == element && command.step.is_layer())
    }

    pub fn swap_parts(&self) -> &[super::SwapPart] {
        &self.swaps.parts
    }

    pub fn swap_parts_of(&self, swap: usize) -> impl Iterator<Item = &super::SwapPart> + Clone {
        self.swaps.parts.iter().filter(move |part| part.swap as usize == swap)
    }

    pub fn frame_time(&self) -> Option<f64> { self.drawn.is_finite().then_some(self.drawn) }

    pub fn dust_time(&self) -> f64 { self.dust_clock.now }

    pub fn dust_wait(&self) -> Option<f64> { self.dust_clock.wake() }

    pub fn dust_loop_at(&self, command: usize) -> Option<&super::DustLoop> {
        let index = self.dust_loops.binary_search_by_key(&command, |known| known.0).ok()?;
        Some(&self.dust_loops[index].1)
    }

    pub(crate) fn click_pie(
        &mut self,
        id: InstanceId,
        pie: &super::pie::Pie,
        frame: Frame,
        local: [f64; 2],
        time: f64,
    ) -> Option<String> {
        self.pies.get_mut(id)?.click(pie, frame, local, time)
    }

    pub(super) fn copy_visible(&self, into: &mut Scene, includes: impl Fn(u32) -> bool) -> bool {
        if self.front != 0 || self.airborne != 0 || self.lifted.is_some() || self.exits.holds_items()
            || !self.entering_media.is_empty() || !self.swaps().is_empty() || !self.loops.is_empty()
            || !self.glass.is_empty() || !self.glass_groups.is_empty() || !self.missing.is_empty()
        {
            return false;
        }
        into.commands.reserve(self.commands.len());
        for (index, command) in self.commands.iter().enumerate() {
            if includes(command.instance) {
                match command.step {
                    Step::Shadow { .. } | Step::Fill { .. } | Step::Content(_) | Step::Control { kind: Kind::Media, .. } => {}
                    Step::Border { stroke, .. } if stroke.dash.count == 0 => {}
                    Step::Group { effect: Effect::Clip(_) | Effect::Viewport(_) | Effect::Opacity(_) | Effect::Composite(_), .. } => {
                        into.open.push(into.commands.len() as u32);
                    }
                    _ => return false,
                }
                into.commands.push(*command);
            }
            while let Some(&at) = into.open.last() {
                let count = into.commands.len();
                let Step::Group { end, .. } = &mut into.commands[at as usize].step else { return false; };
                if *end as usize != index + 1 { break; }
                *end = count as u32;
                into.open.pop();
                if count == at as usize + 1 { into.commands.pop(); }
            }
        }
        into.open.is_empty()
    }

    pub fn body(&self) -> usize {
        self.commands.len().saturating_sub(self.front)
    }

    pub fn is_complete(&self) -> bool {
        !self.overflow
    }

    pub fn sample_masks(&mut self, time: f64) -> &[(u32, super::MaskBand)] {
        self.mask_bands.clear();
        for &group in &self.moving_masks {
            if let Some(Command { step: Step::Group { effect: Effect::Mask { operand, bounds, .. }, .. }, .. }) = self.commands.get(group as usize)
                && let Some(band) = self.masks.get(*operand as usize).and_then(|m| m.at(bounds.width, time))
            {
                self.mask_bands.push((group, band));
            }
        }
        &self.mask_bands
    }

    pub fn reveal(&self, instance: u32) -> Option<super::TextReveal> {
        self.reveals.iter().rev().find(|&&(id, _)| id == instance).map(|&(_, reveal)| reveal)
    }

    pub fn glass_tint(&self, style: super::GlassStyle) -> Option<Rgba> {
        style.shown_tint(self.glass_tints)
    }

    pub(crate) fn is_behind(&self, layout: &PageLayout) -> bool {
        self.shown.is_some_and(|(stamp, ..)| !layout.matches_scene_layout(stamp))
    }

    fn pointer_touches_dynamic_scene(&self, layout: &PageLayout) -> bool {
        self.shown.is_none()
            || self.is_behind(layout)
            || self.has_scene3d
            || self.shaders.iter().flat_map(|shader| shader.textures.iter().flatten())
                .any(|texture| matches!(texture.source, super::TextureSource::Element(_)))
    }

    pub(crate) fn tilt_pointer_changed(
        &self,
        layout: &PageLayout,
        previous: Option<[f64; 2]>,
        point: Option<[f64; 2]>,
    ) -> bool {
        self.pointer_touches_dynamic_scene(layout)
            || self.replayed_rows > 0
            || self
                .tilt_pointers
                .iter()
                .any(|tilt| tilt.local(previous).is_some() || tilt.local(point).is_some())
            || (!self.tilt_refs.is_empty()
                && self.tilt_named_boxes.iter().any(|(name, bounds)| {
                    self.tilt_refs.contains(name)
                        && (bounds.local(previous).is_some() || bounds.local(point).is_some())
                }))
    }

    pub(crate) fn pie_pointer_changed(
        &self,
        layout: &PageLayout,
        previous: Option<[f64; 2]>,
        point: Option<[f64; 2]>,
    ) -> bool {
        self.pointer_touches_dynamic_scene(layout)
            || self
                .pie_pointers
                .iter()
                .any(|pie| pie.changed(previous, point))
    }

    pub fn window_active(&self) -> Option<bool> {
        let ([_, _, active, ..], _) = self.shown?.3?;
        Some(active)
    }

    pub fn backing(&self) -> Option<f64> {
        Some(self.shown?.2.backing)
    }

    pub fn allows_lenses(&self) -> bool {
        !self.reduced_transparency
    }

    pub fn set_reduced_transparency(&mut self, reduced: bool) {
        if self.reduced_transparency != reduced {
            self.reduced_transparency = reduced;
            self.shown = None;
        }
    }

    pub fn flat_turn(&self, effect: Effect) -> Option<Affine> {
        match effect {
            Effect::Transform(t) | Effect::Replica { transform: t, .. } => Some(t),
            Effect::Project { matrix, .. } => self.flat_matrices.get(matrix as usize).copied(),
            _ => None,
        }
    }

    pub fn turn_origin(&self, command: usize) -> [f64; 2] {
        self.known_turn_origin(command).unwrap_or_default()
    }

    pub fn known_turn_origin(&self, command: usize) -> Option<[f64; 2]> {
        let index = self.turn_origins.binary_search_by_key(&command, |&(at, _)| at).ok()?;
        Some(self.turn_origins[index].1)
    }

    pub fn presents(&self, page: &PageLayout, e: u32) -> bool {
        let Some(roots) = &self.presented_roots else { return true };
        let tree = &page.layout.tree;
        let ancestors = std::iter::successors(Some(e), |at| {
            let parent = tree.nodes.get(*at as usize)?.parent;
            tree.nodes.get(parent as usize).map(|_| parent)
        });
        ancestors.take(MAX_DEPTH).any(|at| roots.contains(&page.identity(at)))
    }

    pub fn set_timer_wall(&mut self, wall: Option<f64>) {
        self.timer_wall_override = wall;
        self.presented_roots = None;
        self.shown = None;
    }

    pub fn loop_at(&self, command: usize) -> Option<(&super::Loop, [f64; 2])> {
        let index = self.loops.binary_search_by_key(&command, |known| known.0).ok()?;
        Some((&self.loops[index].1, self.loops[index].2))
    }

    pub fn fin_at(&self, command: usize) -> Option<super::Fin> {
        let after = self.fins.partition_point(|fins| fins.first as usize <= command);
        self.fins[..after].last()?.at(command, self.composed + self.clock)
    }

    pub fn fade_turn(&self, command: usize) -> Option<super::FadeTurn> {
        let key = self.fade_turns.iter().find(|(at, _)| *at == command)?;
        let mut turn = key.1.clone();
        turn.clock = self.clock;
        Some(turn)
    }

    pub fn fade_commands(&self) -> impl ExactSizeIterator<Item = usize> + '_ {
        self.fade_turns.iter().map(|(command, _)| *command)
    }

    pub fn picture_turn(&self, command: usize) -> Option<PictureTurn> {
        let at = self.picture_turns.binary_search_by_key(&command, |entry| entry.0).ok()?;
        Some(PictureTurn { clock: self.clock, composed: self.composed + self.clock, ..self.picture_turns[at].1.clone() })
    }

    pub fn faded_leaf(&self, range: std::ops::Range<usize>) -> Option<f64> {
        match self.commands.get(range)? {
            [Command { step: Step::Content(Op::Picture { .. }) | Step::Fill { .. }, .. }] => Some(1.),
            [Command { step: Step::Group { effect: Effect::Opacity(by), .. }, .. }, Command { step: Step::Fill { .. }, .. }] => Some(*by),
            _ => None,
        }
    }

    pub fn picture_turn_commands(&self) -> impl ExactSizeIterator<Item = usize> + '_ {
        self.picture_turns.iter().map(|(command, _)| *command)
    }

    #[inline]
    pub fn scroller_at(&self, command: usize) -> Option<super::ScrollerFade> {
        let index = self.scrollers.binary_search_by_key(&command, |known| known.0).ok()?;
        Some(self.scrollers[index].1.after(self.composed + self.clock))
    }

    #[inline]
    pub fn playing_at(&self, command: usize) -> Option<(usize, f64, &Playing)> {
        let index = self.playing.binary_search_by_key(&command, |known| known.0).ok()?;
        let (_, end, playing) = &self.playing[index];
        Some((*end, self.composed + self.clock, playing))
    }

    pub fn arc_at(&self, command: usize) -> Option<super::Endless> {
        let index = self.arcs.binary_search_by_key(&command, |known| known.0).ok()?;
        Some(self.arcs[index].1.after(self.composed + self.clock))
    }

    fn repeat_loops(&mut self, first: usize, copies: super::Replicas, [cx, cy]: [f64; 2], mut place: Affine, step: Affine) {
        let end = self.commands.len();
        let loops = self.loops.partition_point(|known| known.0 < first)..self.loops.len();
        let origins = self.turn_origins.partition_point(|known| known.0 < first)..self.turn_origins.len();
        let fins = self.fins.partition_point(|fins| (fins.first as usize) < first)..self.fins.len();
        let arcs = self.arcs.partition_point(|known| known.0 < first)..self.arcs.len();
        let dusts = self.dust_loops.partition_point(|known| known.0 < first)..self.dust_loops.len();
        let scrollers = self.scrollers.partition_point(|known| known.0 < first)..self.scrollers.len();
        let playing = self.playing.partition_point(|known| known.0 < first)..self.playing.len();
        for copy in 1..copies.count {
            let opacity = copies.opacity(copy);
            if first == end || opacity <= 0. {
                break;
            }
            let shift = self.commands.len() - first;
            if self.commands.len() + end - first > MAX_LAYERS {
                self.overflow = true;
                break;
            }
            self.commands.extend_from_within(first..end);
            for command in &mut self.commands[first + shift..] {
                if let Step::Group { end, .. } = &mut command.step {
                    *end += shift as u32;
                }
            }
            if let Step::Group { effect, .. } = &mut self.commands[first + shift].step {
                let transform = Affine::moved(-cx, -cy).then(place).then(Affine::moved(cx, cy));
                *effect = Effect::Replica { transform, opacity };
            }
            for at in loops.clone() {
                let (command, known, pivot) = &self.loops[at];
                self.loops.push((command + shift, known.later(f64::from(copy) * copies.delay), *pivot));
            }
            for at in fins.clone() {
                self.fins.push(self.fins[at].after(shift as u32));
            }
            for at in scrollers.clone() {
                let (command, fade) = self.scrollers[at];
                self.scrollers.push((command + shift, fade));
            }
            for at in playing.clone() {
                let (start, end, one) = &self.playing[at];
                self.playing.push((start + shift, end + shift, one.clone()));
            }
            for at in arcs.clone() {
                let (command, arc) = self.arcs[at];
                self.arcs.push((command + shift, arc));
            }
            for at in dusts.clone() {
                let (command, dust) = self.dust_loops[at].clone();
                self.dust_loops.push((command + shift, dust));
            }
            for at in origins.clone() {
                let (command, origin) = self.turn_origins[at];
                self.turn_origins.push((command + shift, origin));
            }
            place = place.then(step);
        }
    }

    pub(super) fn repeat_group(&mut self, at: usize) -> usize {
        let copy = self.commands.len();
        if let Some(origin) = self.known_turn_origin(at) {
            self.turn_origins.push((copy, origin));
        }
        self.commands.push(self.commands[at]);
        copy
    }

    fn clear(&mut self) {
        self.rolling = None;
        self.coverage = None;
        self.timer_wall = None;
        self.timer_events.clear();
        self.swaps.clear();
        self.sprite_notes.clear();
        self.sprite_images.clear();
        self.map_images.clear();
        self.game.clear();
        self.game_pictures.pending = false;
        self.turn_origins.clear();
        self.bends = false;
        self.loops.clear();
        self.cleanup = None;
        self.fins.clear();
        self.arcs.clear();
        self.dust_loops.clear();
        self.picture_turns.clear();
        self.fade_turns.clear();
        self.scrollers.clear();
        self.playing.clear();
        self.commands.clear();
        self.pin_groups.clear();
        self.lifted = None;
        self.airborne = 0;
        self.airborne_poses.clear();
        self.pure = 0..0;
        self.entering_media.clear();
        self.exits.unseen.clear();
        self.front = 0;
        self.scrubbers.clear();
        self.pie_pointers.clear();
        self.tilt_pointers.clear();
        self.tilt_refs.clear();
        self.tilt_named_boxes.clear();
        self.has_scene3d = false;
        self.icons.clear();
        self.specks.clear();
        self.paths.clear();
        self.traces.clear();
        self.waves_shown.clear();
        self.waves_leaving.clear();
        self.glass_groups.clear();
        self.glass_group_hosts.clear();
        self.glass.clear();
        self.projected_backdrops.clear();
        self.tabs.clear();
        self.raised_switches.clear();
        self.tab_parts.clear();
        self.masks.clear();
        self.mask_bands.clear();
        self.reveals.clear();
        self.moving_masks.clear();
        self.filters.clear();
        self.matrices.clear();
        self.flat_matrices.clear();
        self.gradients.clear();
        self.viewport_gradients.clear();
        self.stops.clear();
        self.pixels.clear();
        self.patterns.clear();
        self.arts.clear();
        self.row_labels.clear();
        self.letters.clear();
        self.shaders.clear();
        self.passive_shader_clock = false;
        self.dashes.clear();
        self.missing.clear();
        self.bent_backdrops.clear();
        self.hscrolls.clear();
        self.order.clear();
        self.open.clear();
        self.seen.clear();
        self.guarded_before = self.is_shielded();
        (self.guarded, self.shows_secret, self.focused_field_seen, self.overflow, self.depth) = (false, false, false, false, 0);
        (self.breaks, self.kept, self.listed) = (0, 0, 0);
        #[cfg(test)]
        self.visited.clear();
        self.kept_ranges.clear();
        self.paint_wake = None;
        (self.wake, self.turns_at, self.field_wake, self.due, self.is_paced) = (None, None, None, f64::INFINITY, false);
    }
}

struct Pass<'a> {
    viewport: Option<Frame>,
    includes: Option<&'a dyn Fn(u32) -> bool>,
    stage: Option<Stage>,
    answers: super::answers::AnswerTargets,
    grid: Grid,
    presenting: bool,
    transforms: bool,
    signs: bool,
}

#[derive(Clone, Copy)]
struct ScopeRare<'a> {
    pinned: &'a [u32],
    unshadowed: Option<&'a Frame>,
    physics: Option<(InstanceId, body::Container)>,
    chosen: Option<u32>,
    cube: Option<u32>,
    shift: Option<&'a Shift>,
    holding_exit: bool,
    rim: Option<Frame>,
}

impl ScopeRare<'_> {
    const EMPTY: Self = Self {
        pinned: &[],
        unshadowed: None,
        physics: None,
        chosen: None,
        cube: None,
        shift: None,
        holding_exit: false,
        rim: None,
    };
}

#[derive(Clone, Copy)]
struct Scope<'a> {
    pass: &'a Pass<'a>,
    rare: Option<&'a ScopeRare<'a>>,
    clip: Frame,
    origin: [f64; 2],
    ink: Ink,
}

#[derive(Clone, Copy)]
struct Shift {
    t: Affine,
    is_uneven: bool,
}

impl Shift {
    const NONE: Self = Self { t: Affine { a: 1., b: 0., c: 0., d: 1., tx: 0., ty: 0. }, is_uneven: false };
}

impl<'a> Scope<'a> {
    #[inline(always)]
    fn stage(&self) -> Option<Stage> {
        self.pass.stage
    }

    #[inline(always)]
    fn presenting(&self) -> bool {
        self.pass.presenting
    }

    #[inline(always)]
    fn transforms(&self) -> bool {
        self.pass.transforms
    }

    #[inline(always)]
    fn answers(&self) -> super::answers::AnswerTargets {
        self.pass.answers
    }

    #[inline(always)]
    fn signs(&self) -> bool {
        self.pass.signs
    }

    #[inline(always)]
    fn grid(&self) -> Grid {
        self.pass.grid
    }

    #[inline(always)]
    fn pinned(&self) -> &'a [u32] {
        self.rare.map_or(&[], |rare| rare.pinned)
    }

    #[inline(always)]
    fn unshadowed(&self) -> Option<&'a Frame> {
        self.rare.and_then(|rare| rare.unshadowed)
    }

    #[inline(always)]
    fn physics(&self) -> Option<(InstanceId, body::Container)> {
        self.rare.and_then(|rare| rare.physics)
    }

    #[inline(always)]
    fn chosen(&self) -> Option<u32> {
        self.rare.and_then(|rare| rare.chosen)
    }

    #[inline(always)]
    fn cube(&self) -> Option<u32> {
        self.rare.and_then(|rare| rare.cube)
    }

    #[inline(always)]
    fn shift(&self) -> Option<&'a Shift> {
        self.rare.and_then(|rare| rare.shift)
    }

    #[inline(always)]
    fn holding_exit(&self) -> bool {
        self.rare.is_some_and(|rare| rare.holding_exit)
    }

    #[inline(always)]
    fn rim(&self) -> Option<Frame> {
        self.rare.and_then(|rare| rare.rim)
    }

    #[inline(always)]
    fn rare_or_empty(&self) -> ScopeRare<'a> {
        self.rare.copied().unwrap_or(ScopeRare::EMPTY)
    }

    #[inline(always)]
    fn is_shifted(&self) -> bool {
        self.rare.is_some_and(|rare| rare.shift.is_some_and(|shift| shift.is_uneven))
    }

    #[inline(always)]
    fn visible_clip(&self) -> Frame {
        match self.pass.viewport {
            Some(viewport) if self.shift().is_none() => crossing(self.clip, viewport),
            _ => self.clip,
        }
    }

    #[inline(always)]
    fn reach(&self) -> Frame {
        if self.is_shifted() { widened_clip(self.clip, 1.0 / self.pass.grid.density().max(1.)) } else { self.clip }
    }

    #[inline(always)]
    fn transform(&self) -> Affine {
        self.shift().unwrap_or(&Shift::NONE).t
    }
}

fn is_even_affine(t: Affine) -> bool {
    t.b.abs() < 1e-9 && t.c.abs() < 1e-9 && t.a > 0. && (t.a - t.d).abs() <= t.a * 1e-4
}

pub(super) fn off_grid(bounds: Frame, scale: f64) -> bool {
    [bounds.x, bounds.y, bounds.x + bounds.width, bounds.y + bounds.height]
        .into_iter()
        .any(|edge| (edge * scale - (edge * scale).round()).abs() >= 0.01)
}

pub(super) struct Pen<'a> {
    pub(super) element: u32,
    pub(super) instance: u32,
    pub(super) unseen: bool,
    pub(super) into: &'a mut Scene,
}

impl Scene {
    pub fn game_picture_stats(&self) -> (usize, u64, bool) {
        let p = &self.game_pictures;
        (p.count(), p.drawn, p.pending)
    }

    pub(crate) fn scroll_pins(&mut self, offset: f64) -> bool {
        if self.pin_groups.is_empty() { return false; }
        for (start, group) in &self.pin_groups {
            if group.fixed { continue; }
            let Some(Command { step: Step::Group { effect: Effect::Transform(t), .. }, .. }) = self.commands.get_mut(*start) else { return false };
            t.ty = -offset;
        }
        true
    }

    pub fn pin_motion(&self, command: usize) -> Option<(super::PinBounds, f64)> {
        let at = self.pin_groups.binary_search_by_key(&command, |(start, _)| *start).ok()?;
        self.pin_groups[at].1.motion
    }

    fn begin_pins(&mut self, element: u32, instance: u32, offset: f64, motion: Option<(super::PinBounds, f64)>, fixed: bool) {
        self.breaks += 1;
        let parent = self.open.last().copied();
        if motion.is_none() && let Some((start, group)) = self.pin_groups.last()
            && group.motion.is_none() && !group.fixed && group.parent == parent
            && let Some(Command { step: Step::Group { end, .. }, .. }) = self.commands.get(*start)
            && *end as usize == self.commands.len()
        {
            self.open.push(*start as u32);
        } else {
            self.pin_groups.push((self.commands.len(), PinGroup { parent, motion, fixed }));
            self.pen(element, instance).open(Effect::Transform(Affine::moved(0., if fixed { 0. } else { -offset })));
        }
    }

    pub(super) fn pen(&mut self, element: u32, instance: u32) -> Pen<'_> {
        Pen { element, instance, unseen: false, into: self }
    }
}

impl Pen<'_> {
    pub(super) fn bar(&mut self, view: View) -> &mut super::linear_bar::Motion {
        self.into.bars.of(view)
    }

    pub(super) fn scrubber(&mut self, part: super::linear_bar::Scrubber, frame: Frame) {
        self.into.scrubbers.insert(self.element, part);
        self.put(Step::Content(Op::Picture { frame, radius: 0. }));
    }

    pub(super) fn icon(&mut self, icon: super::PlacedIcon) {
        self.into.icons.entry(self.element).or_default().push(icon);
    }

    pub(super) fn put_icons(&mut self, frame: Frame) {
        if self.into.icons.contains_key(&self.element) {
            self.put(Step::Content(Op::Picture { frame, radius: 0. }));
        }
    }

    pub(super) fn level(&self) -> usize {
        self.into.open.len()
    }

    pub(super) fn again(&mut self, seconds: f64) {
        if !self.unseen {
            self.into.wake = Some(self.into.wake.map_or(seconds, |wake| wake.min(seconds)));
        }
    }

    pub(super) fn turn(&mut self, fins: super::spinner::Fins, seconds: f64) {
        if !self.unseen && !self.into.native_loops {
            self.turn_in(seconds);
            self.into.fins.push(fins);
        }
    }

    pub(super) fn fade(&mut self, clock: super::ScrollerFade, seconds: f64) {
        if !self.unseen {
            self.turn_in(seconds);
            self.into.scrollers.push((self.into.commands.len(), clock));
        }
    }

    pub(super) fn arc(&mut self, arc: super::Endless, seconds: f64) {
        if !self.unseen {
            self.turn_in(seconds);
            self.into.arcs.push((self.into.commands.len(), arc));
        }
    }

    pub(super) fn reached(&self) -> usize {
        self.into.commands.len()
    }

    pub(super) fn plays(&mut self, first: usize, (art, spot): (Option<u32>, [f64; 2]), playing: Playing, seconds: f64) {
        if self.unseen {
            return;
        }
        if first == self.reached() {
            self.put(Step::Spark { art, spot, scale: 0., side: 0., tint: None, color: [0.; 4] });
        }
        if first == self.reached() {
            return self.again(seconds);
        }
        self.into.playing.push((first, self.reached(), playing));
        self.turn_in(seconds);
    }

    fn turn_in(&mut self, seconds: f64) {
        self.into.turns_at = Some(self.into.turns_at.map_or(seconds, |at| at.min(seconds)));
    }

    fn repaint_in(&mut self, seconds: f64) {
        if !self.unseen {
            self.into.paint_wake = Some(self.into.paint_wake.map_or(seconds, |wake| wake.min(seconds)));
        }
    }

    fn dusts(&mut self, retained: bool) {
        if !self.unseen && let Some(wait) = self.into.dust_wait() {
            if retained { self.turn_in(wait); } else { self.repaint_in(wait); }
        }
    }

    pub(super) fn native_cycle(&self) -> bool {
        self.into.native_loops
    }

    fn finish_at(&mut self, end: f64) {
        self.into.cleanup = Some(self.into.cleanup.map_or(end, |old| old.min(end)));
        self.into.breaks += 1;
    }

    pub(super) fn play(&mut self, movement: super::Loop, pivot: [f64; 2]) {
        if let Some(end) = movement.cleanup() { self.finish_at(end); }
        self.into.loops.push((self.into.commands.len(), movement, pivot));
    }

    pub(super) fn endless(&mut self, seconds: f64) {
        if !self.into.native_loops {
            self.repaint_in(seconds);
        }
    }

    pub(super) fn stops(&mut self) -> &mut Vec<(f64, Rgba)> {
        &mut self.into.stops
    }

    pub(super) fn shade(&mut self, gradient: SceneGradient) -> u32 {
        self.into.gradients.push(gradient);
        self.into.gradients.len() as u32 - 1
    }

    pub(super) fn pixels(&mut self, picture: Arc<Pixels>) -> u32 {
        self.into.pixels.push(picture);
        self.into.pixels.len() as u32 - 1
    }

    pub(super) fn pattern(&mut self, pattern: Pattern) -> u32 {
        self.into.patterns.push(pattern);
        self.into.patterns.len() as u32 - 1
    }

    pub(super) fn shader(&mut self, shader: SceneShader) -> u32 {
        self.into.shaders.push(shader);
        self.into.shaders.len() as u32 - 1
    }

    pub(super) fn has_shader_clock(&self, view: View) -> bool {
        self.into.clocks.get(view.id).is_some()
    }

    pub(super) fn shader_clock(&mut self, view: View, name: Option<&Arc<str>>, effect: bool) -> &mut ShaderClock {
        let own = self.into.clocks.of_new(view, || ShaderPlayback {
            shared: name.cloned(), time: ShaderClock::default(), frames: effect.then(Arc::default),
        });
        if own.shared.as_ref() != name {
            own.time = ShaderClock::default();
            own.shared = name.cloned();
        }
        match name {
            Some(name) => self.into.named_clocks.entry(name.clone()).or_default(),
            None => &mut own.time,
        }
    }

    pub(super) fn ring(&mut self, view: View) -> Option<&mut super::infinite::Motion> {
        let Scene { rings, open, exits, native_loops, .. } = &mut *self.into;
        let is_unseen = !*native_loops && open.iter().any(|&group| exits.unseen.binary_search(&(group as usize)).is_ok());
        (!is_unseen || rings.get(view.id).is_some()).then(|| rings.of(view))
    }

    fn path_glass(&mut self, path: u32, frame: Frame, even_odd: bool, glass: super::GlassStyle, theme: &super::Theme) {
        let (fill, stroke) = if glass.baked && !self.into.reduced_transparency {
            let base = glass.baked_fill(theme);
            let fill = if glass.shadow {
                let coat = base[3] * (2. - base[3]);
                let shade = if glass.dark { 0.32 } else { 0.13 };
                let alpha = 1. - (1. - coat) * (1. - shade * base[3]);
                let share = if alpha > 0. { coat / alpha } else { 0. };
                [base[0] * share, base[1] * share, base[2] * share, alpha]
            } else {
                base
            };
            (fill, None)
        } else {
            let tint = glass.shown_tint(self.into.glass_tints);
            let fill = super::glass_fill(theme, glass.dark, tint, glass.strength, self.into.reduced_transparency);
            let stroke = glass.border.then_some(Stroke {
                width: 0.5, color: flat_border(glass.dark),
                dash: TableRange::default(), phase: 0., trim: None, cap: Cap::Butt, join: Join::Miter,
            });
            (fill, stroke)
        };
        let start = self.into.commands.len() as u32;
        self.put(Step::Path { path, frame, fits: true, fill: Some(fill), even_odd, stroke });
        self.into.glass.push((TableRange { start, count: 1 }, glass));
    }

    pub(super) fn scene(&mut self) -> &mut Scene {
        self.into
    }

    pub(super) fn raise_switch(&mut self, glass: super::ThumbGlass) {
        let command = self.into.commands.len() as u32;
        self.into.raised_switches.push(super::SwitchLook { command, glass });
    }

    pub(super) fn switch_tracks(&self, id: InstanceId, time: f64, unit: f64, off: Rgba, on: Rgba) -> (Option<super::Loop>, Option<super::Loop>) {
        self.into.toggle_positions[&id].tracks(time, unit, off, on)
    }

    pub(super) fn toggle_position(&mut self, id: InstanceId, value: bool, disabled: bool, unit: f64, now: Option<f64>) -> super::toggle::Shown {
        let native = self.native_cycle();
        let lenses = self.into.allows_lenses() && (!native || self.into.raises_thumbs);
        let held = self.into.held_switch.filter(|held| held.0 == id);
        let preview = held.and_then(|held| held.1);
        let chosen = self.into.chosen_switches.iter().find(|chosen| chosen.0 == id);
        let on = preview.map(|preview| preview.0).or_else(|| chosen.map(|chosen| chosen.1)).unwrap_or(value);
        let command = self.into.commands.len() as u32;
        let position = self.into.toggle_positions.entry(id).or_insert_with(|| super::toggle::Position::new(on));
        position.command = command;
        let offset = preview.map_or(0.0, |preview| preview.1);
        let pressed = held.is_some() && !disabled;
        let cancelled = std::mem::take(&mut position.cancelled);
        let now = now.filter(|_| !cancelled);
        let lens_time = now.filter(|_| lenses);
        let (glass, raising) = position.glass(pressed, unit, lens_time);
        position.native = native.then_some((on, pressed, now.is_some(), offset));
        if native {
            let (place, moving) = position.update(on, now);
            let (_, pull, pulled) = position.hold(pressed, offset, now);
            let glass = glass.map(|glass| {
                let x = glass.frame.x + 14. * (place - f64::from(on)) * unit + pull - offset;
                super::ThumbGlass { frame: Frame { x, ..glass.frame }, ..glass }
            });
            if raising || glass.is_some() && (moving || pulled) { self.again(FRAME); }
            return super::toggle::Shown {
                source: now.map(|time| (id, time)), place: f64::from(on), lift: f64::from(pressed), offset, glass,
            };
        }
        let (place, moving) = position.update(on, now);
        let (lift, offset, pulled) = position.hold(pressed, offset, now);
        if moving || pulled || raising { self.again(FRAME); }
        super::toggle::Shown { source: None, place, lift, offset, glass }
    }

    pub(super) fn screen(&self) -> [f64; 2] {
        self.into.shown.map_or([0.0; 2], |shown| [shown.1.width, shown.1.height])
    }

    pub(super) fn turns(&mut self, id: InstanceId) -> &mut Turns {
        let turns = self.into.turns.entry(id).or_default();
        turns.drawn = true;
        turns
    }

    pub(super) fn put(&mut self, step: Step) {
        let (element, instance) = (self.element, self.instance);
        if self.into.commands.len() == self.into.commands.capacity() && self.into.commands.len() >= 256 {
            self.into.commands.reserve_exact(self.into.commands.len() / 4);
        }
        self.into.commands.push(Command { element, instance, step });
    }

    fn path_shadow(&mut self, shadow: Step, track: Option<&super::Loop>) {
        let shader = self.into.commands.last().and_then(|command| match command.step {
            Step::Group { effect: effect @ Effect::Shader { .. }, end: 0 } if command.element == self.element => Some(effect),
            _ => None,
        });
        if shader.is_some() {
            self.into.open.pop();
            self.into.commands.pop();
        }
        if let Some(track) = track {
            self.play(track.clone(), [0.; 2]);
        }
        self.put(shadow);
        if let Some(effect) = shader {
            self.open(effect);
        }
    }

    pub(super) fn open(&mut self, effect: Effect) {
        self.into.open.push(self.into.commands.len() as u32);
        self.put(Step::Group { effect, end: 0 });
    }

    fn has_look(&self) -> bool {
        let own = self.into.open.iter().rev().filter_map(|&at| self.into.commands.get(at as usize));
        own.take_while(|command| command.element == self.element).any(|command| matches!(command.step, Step::Group { effect, .. } if effect.is_look()))
    }

    pub(super) fn close(&mut self, above: usize) {
        while self.into.open.len() > above {
            let Some(at) = self.into.open.pop() else { return };
            let now = self.into.commands.len();
            if let Step::Group { end, .. } = &mut self.into.commands[at as usize].step {
                *end = now as u32;
            }
            if now == at as usize + 1 {
                if !self.unseen && let Step::Group { effect, .. } = self.into.commands[at as usize].step
                    && (matches!(effect, Effect::Capture(_)) || self.native_cycle()
                        && (matches!(effect, Effect::Shadow { .. } | Effect::Transform(_)) || self.into.loop_at(at as usize).is_some()))
                {
                    continue;
                }
                if matches!(self.into.commands[at as usize],
                    Command { step: Step::Group { effect, .. }, element, .. }
                    if (effect.is_look() || matches!(effect, Effect::Clip(_) | Effect::Transform(_))) && self.into.exits.leaves_from(element))
                {
                    self.into.breaks += 1;
                } else {
                    self.into.cut_commands(at);
                }
            }
        }
    }
}

fn all_source() -> Frame {
    let extent = f64::from(f32::MAX);
    Frame { x: -extent, y: -extent, width: 2. * extent, height: 2. * extent }
}

fn faded(mut color: Rgba, by: f64) -> Rgba {
    color[3] *= by;
    color
}

pub(super) fn stretched(from: [f64; 2], to: [f64; 2], size: [f64; 2]) -> [f64; 2] {
    let [w, h] = size;
    if !(w > 0.0 && h > 0.0) {
        return to;
    }
    let (x, y) = ((to[0] - from[0]) / w, (to[1] - from[1]) / h);
    let length = x * x + y * y;
    if !(length > 0.0) {
        return to;
    }
    let (dx, dy) = (x / w / length, y / h / length);
    let reach = dx * dx + dy * dy;
    [from[0] + dx / reach, from[1] + dy / reach]
}

pub(super) fn axial(from: [f64; 2], to: [f64; 2], size: [f64; 2], stops: &mut Vec<(f64, Rgba)>, first: usize) -> GradientShape {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    let length = dx.hypot(dy);
    if !(length > 0.0) {
        let last = stops[first..].last().map_or([0.0; 4], |stop| stop.1);
        stops.truncate(first);
        stops.extend([(0.0, last), (1.0, last)]);
        return GradientShape::Linear { angle: 180.0 };
    }
    let (ux, uy) = (dx / length, dy / length);
    let span = (ux.abs() * size[0] + uy.abs() * size[1]).max(0.001);
    let middle = size[0] / 2.0 * ux + size[1] / 2.0 * uy;
    let offset = from[0] * ux + from[1] * uy - (middle - span / 2.0);
    for stop in &mut stops[first..] {
        stop.0 = (offset + stop.0 * length) / span;
    }
    GradientShape::Linear { angle: dy.atan2(dx).to_degrees() + 90.0 }
}

fn rounds(kind: Kind) -> bool {
    !matches!(
        kind,
        Kind::Divider
            | Kind::Toggle
            | Kind::ColorPicker
            | Kind::Progress
            | Kind::Slider
            | Kind::StepSlider
            | Kind::RadialProgress
            | Kind::InfiniteProgress
            | Kind::VoiceBlob
            | Kind::PieChart
            | Kind::FireTimer
            | Kind::Chart
            | Kind::ChartPreview
            | Kind::ChartLegend
            | Kind::GlassWave
    )
}

pub(super) fn is_plain(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::VStack
            | Kind::HStack
            | Kind::ZStack
            | Kind::Spacer
            | Kind::Button
            | Kind::Scroll
            | Kind::HScroll
            | Kind::List
            | Kind::HList
            | Kind::Grid
            | Kind::Wrap
            | Kind::Fits
            | Kind::Rect
            | Kind::Circle
    ) || kind.transparent()
}

fn clips_itself(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Image
            | Kind::Media
            | Kind::TextField
            | Kind::SearchField
            | Kind::TokenField
    )
}

fn intervals(pattern: &[f64]) -> Option<Vec<f64>> {
    if !pattern.contains(&0.0) {
        return Some(pattern.to_vec());
    }
    let mut found: Vec<f64> = Vec::new();
    for _ in 0..1 + pattern.len() % 2 {
        for &length in pattern {
            if found.len() >= 2 && found.last() == Some(&0.0) {
                found.pop();
                if let Some(last) = found.last_mut() {
                    *last += length;
                }
            } else {
                found.push(length);
            }
        }
    }
    match found[..] {
        [_, 0.0] => Some(Vec::new()),
        [0.0, _] => None,
        _ => Some(found),
    }
}

#[inline(always)]
fn keep_drawn<K, V>(map: &mut Map<K, V>, mut drawn: impl FnMut(&mut V) -> &mut bool) {
    if !map.is_empty() {
        map.retain(|_, item| std::mem::take(drawn(item)));
    }
}

fn flat_border(dark: bool) -> Rgba {
    if dark { [1., 1., 1., 0.12] } else { [0., 0., 0., 0.06] }
}

impl PageLayout {
    pub fn lenses_children(&self, element: u32) -> bool {
        self.effects.get(&element).and_then(|effect| effect.extra.as_ref()).is_some_and(|extra| extra.content_lensing)
    }

    pub fn prepares_entering_media(&self) -> bool {
        self.matching.matches_views
    }

    pub fn scene(&mut self, viewport: Size, grid: Grid, into: &mut Scene) -> bool {
        self.stage_scene(None, viewport, grid, into, None, false, super::Exits::Drawn)
    }

    pub fn scene_at(&mut self, stage: Stage, viewport: Size, grid: Grid, into: &mut Scene) -> bool {
        self.stage_scene(Some(stage), viewport, grid, into, None, false, super::Exits::Drawn)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn stage_scene(&mut self, stage: Option<Stage>, viewport: Size, grid: Grid, into: &mut Scene, entrance_wake: Option<Option<f64>>, flights: bool, exits: super::Exits) -> bool {
        let stamp = self.stamp();
        let rules = stage.map(|stage| ([stage.reduces_motion, stage.is_tracking, stage.active, stage.moves_waves, stage.rests, self.tabs.flat, self.tabs.turns_motion], stage.pause_loops));
        let shown = Some((stamp, viewport, grid, rules));
        let now = stage.map_or(f64::NEG_INFINITY, |stage| stage.time);
        if self.game_queries.is_some() && into.simulations.lock().is_ok_and(|mut s| std::mem::take(&mut s.changed)) {
            into.shown = None;
        }
        if !flights && into.shown == shown && into.native_loops == self.native_loops && !self.tabs.is_stale() && (now == into.drawn || !into.passive_shader_clock && now < into.due && (now > into.drawn || !into.draws_emitters())) {
            let passed = into.drawn - now;
            into.wake = into.wake.map(|wake| wake + passed);
            into.turns_at = into.turns_at.map(|at| at + passed);
            into.field_wake = into.field_wake.map(|at| at + passed);
            into.drawn = now;
            return false;
        }
        let same = into.shown.is_some_and(|(old, _, on, old_rules)| {
            (old[0], old[2], on, old_rules) == (stamp[0], stamp[2], grid, rules)
        }) && into.native_loops == self.native_loops
            && into.theme_gen == self.theme.generation()
            && into.pictures == self.pictures
            && into.turn == self.scene_turn;
        let renumbered = into.shown.is_none_or(|(old, ..)| old[1] != stamp[1]);
        let only_scrolls = same && !renumbered && now < into.due && !into.exits.is_leaving() && !self.effects.has_scroll_paths()
            && into.shown.is_some_and(|(old, size, ..)| (old[4], size) == (stamp[4], viewport));
        if into.shown.is_none_or(|(old, size, ..)| (old, size) != (stamp, viewport)) {
            into.still_since = now;
        }
        self.movers.begins_loops = now - into.still_since >= STILL;
        self.movers.shows_exits = exits == super::Exits::Drawn && self.has_exit_styles();
        let was_overflow = into.overflow;
        #[cfg(test)]
        let allow_keep = !into.skip_keep;
        #[cfg(not(test))]
        let allow_keep = true;
        into.keep_switches();
        if self.answers.is_due && !into.toggle_positions.is_empty() {
            self.forget_answers();
        }
        into.turn_over(allow_keep && same && !was_overflow);
        into.native_loops = self.native_loops;
        into.raises_thumbs = self.raises_thumbs;
        self.follow_page();
        self.refresh_defaults();
        self.movers.time = stage.map(|stage| stage.time);
        self.movers.media_offset = stage.map_or(0.0, |stage| stage.media_offset);
        self.movers.is_calm = stage.is_some_and(|stage| stage.reduces_motion);
        self.movers.is_active = stage.is_none_or(|stage| stage.active);
        self.movers.moves_waves = stage.is_none_or(|stage| stage.moves_waves);
        self.movers.pause_loops = stage.map_or(super::PauseLoops::None, |stage| stage.pause_loops);
        if let Some(wake) = entrance_wake {
            into.wake = wake;
        } else {
            self.entrances.hosted = self.entrances.retained && self.native_loops && exits == super::Exits::Hosted;
            self.begin_entrances(stage, viewport, grid, &mut into.wake);
        }
        let (row_frames, row_cleanup) = self.row_timing(now);
        if let Some(wake) = row_frames {
            into.wake = Some(into.wake.map_or(wake, |other| other.min(wake)));
        }
        into.cleanup = self.entrances.cleanup().into_iter().chain(self.matching.cleanup()).chain(self.content_cleanup()).chain(row_cleanup).reduce(f64::min);
        if stage.is_some() {
            self.begin_motion([viewport.width, viewport.height], grid, self.layout.right_to_left);
        }
        self.begin_naps(stage);
        self.tilts.begin();
        self.cubes.begin();
        if self.follow_tabs(stage, grid, into.allows_lenses()) {
            into.wake = Some(into.wake.map_or(FRAME, |wake| wake.min(FRAME)));
        }
        into.changing_width = into.shown.is_some_and(|(_, previous, ..)| previous.width != viewport.width);
        into.resting_rows = 0;
        into.retained_rows = 0;
        into.settling_rows = 0;
        into.last_spinner = 0;
        let quiet = allow_keep && self.reuses_rows
            && !self.signs.shows()
            && !self.matching.watches()
            && self.row_flights.is_empty()
            && self.row_drag.is_none()
            && self.tabs.element().is_none()
            && !self.tilts.aims();
        into.records = quiet;
        into.keeps = quiet && same && !was_overflow && !std::mem::take(&mut into.has_other_switches);
        into.renumbered = renumbered;
        if !into.keeps {
            into.last.seen.clear();
        }
        into.shown = shown;
        into.pictures = self.pictures;
        into.theme_gen = self.theme.generation();
        into.glass_tints = self.theme.glass_tints();
        self.scene_turn += 1;
        into.turn = self.scene_turn;
        if !only_scrolls { into.scrolls_since = into.turn; }
        into.begin_wallpapers();
        into.swaps.begin();
        keep_drawn(&mut into.sprites, |item| &mut item.drawn);
        keep_drawn(&mut into.checkmarks, |p| &mut p.drawn);
        keep_drawn(&mut into.dusts, |fade| &mut fade.drawn);
        if let Some(stage) = stage {
            into.dust_clock.advance(stage.time, stage.active);
        }
        into.remember_living(self);
        let clip = Frame { x: 0.0, y: 0.0, width: viewport.width, height: viewport.height + self.draws_below };
        let clip = if self.overflows_viewport { widened_clip(clip, 32768.) } else { clip };
        if self.root() != NIL {
            self.reaches.resize(self.paints.len(), Reach::UNKNOWN);
            let transforms = !self.poses.is_empty() || !self.watched.is_empty()
                || self.effects.has_scroll_paths() || self.entrances.moves() || self.matching.has_transforms() || !self.row_flights.is_empty() || self.row_drag.is_some();
            let pass = Pass { viewport: None, includes: None, stage, answers: self.answers.targets(), grid, presenting: stage.is_some(), transforms, signs: self.signs.shows() };
            let scope = Scope { pass: &pass, rare: None, clip, origin: [0.0; 2], ink: Ink::NONE };
            let root = self.root();
            Traversal::Layout(self).compose(root, &scope, into);
            if self.row_drag.is_some() {
                let first = into.commands.len();
                Traversal::Layout(self).show_dragged_row(&scope, into);
                into.lifted = (first < into.commands.len()).then_some(first);
            }
            let start = into.commands.len();
            for at in 0..self.concealed.airborne.len() {
                let e = self.concealed.airborne[at];
                let (place, local) = (self.frame_after(e, None), self.projected_frame(e));
                let origin = [place.x - local.x, place.y - local.y];
                let clip = widened_clip(clip, 32768.);
                let mut pen = Pen { element: e, instance: self.instance_of(e), unseen: false, into };
                let level = pen.level();
                let mut rare = scope.rare_or_empty();
                let shift;
                if let Some(&(_, world, t)) = pen.into.airborne_poses.iter().find(|entry| entry.0 == e) {
                    rare.physics = world;
                    let [x, y] = self.concealed.slide;
                    let t = t.then(Affine::moved(-x, -y));
                    shift = Shift { t, is_uneven: !is_even_affine(t) };
                    rare.shift = Some(&shift);
                    if t != Shift::NONE.t { pen.open(Effect::Transform(t)); }
                }
                Traversal::Layout(self).compose_layer(e, &Scope { origin, clip, rare: Some(&rare), ..scope }, false, pen.into);
                pen.close(level);
            }
            into.airborne = into.commands.len() - start;
            self.draw_outline(into);
            if self.native_loops && empty(clip) && into.commands.is_empty() {
                let mut instance = 0;
                while let Some(element) = self.element(instance) {
                    let kind = self.layout.tree.n(element).kind;
                    if kind.is_input() && !self.is_out_of_sight(element) {
                        let frame = self.shifted_frame(element);
                        into.commands.push(Command { element, instance: instance as u32, step: Step::Control { kind, frame } });
                    }
                    instance += 1;
                }
            }
        }
        if let Some(stage) = stage && !into.sample_masks(stage.time).is_empty() && !into.native_loops {
            into.masked_at = stage.time;
            into.turns_at = Some(into.turns_at.map_or(FRAME, |at| at.min(FRAME)));
        }
        if !into.sprite_notes.is_empty() && self.sprite_notes.is_empty() {
            std::mem::swap(&mut self.sprite_notes, &mut into.sprite_notes);
        }
        if into.simulations.lock().is_ok_and(|mut s| s.finish()) {
            into.wake = Some(into.wake.map_or(FRAME, |wake| wake.min(FRAME)));
        }
        into.game_pictures.finish(into.turn);
        if let Some(queries) = &self.game_queries && let Ok(mut target) = queries.lock() {
            target.clone_from(&into.game);
            target.attach_physics(&into.simulations);
        }
        let track_exits = exits != super::Exits::Skipped;
        if track_exits {
            let body = into.body();
            into.exits.is_hosted = exits == super::Exits::Hosted;
            into.exits.marker = into.tab_parts.marker.clone();
            into.exits.picked = into.tabs.iter().find(|look| look.picked).map(|look| look.command as usize);
            into.exits.update(self, stage, viewport, grid, &into.commands[..body], into.airborne, &into.waves_shown, &into.turn_origins, &mut into.wake);
            into.cleanup = into.cleanup.into_iter().chain(into.exits.cleanup).reduce(f64::min);
            into.follow_leaving_waves(now);
        } else if into.exits.holds_items() {
            into.exits.clear();
        }
        self.finish_partings(track_exits, into.exits.is_leaving(), viewport);
        self.movers.end_updates();
        self.movers.naps.close();
        if into.last.commands.capacity() / 4 > into.commands.len().max(256) {
            into.last = keep::WrittenScene::default();
        }
        into.paint_only = into.wake.is_none();
        into.wake = into.combined_wake();
        into.paint_wake = None;
        into.due = into.next_wake().map_or(f64::INFINITY, |wake| if wake > FRAME { now + wake } else { now }).min(into.cleanup.unwrap_or(f64::INFINITY));
        (into.drawn, into.composed) = (now, now);
        true
    }

    pub(crate) fn posed(&self, e: u32, frame: Frame) -> Option<Affine> {
        self.on_path(e, frame, self.turn_of(e, frame))
    }

    pub fn turn_of(&self, e: u32, frame: Frame) -> Option<Affine> {
        let turn = self.turn(e);
        (turn != Turn::STILL).then(|| self.turned(e, turn, frame))
    }

    fn on_path(&self, e: u32, frame: Frame, pose: Option<Affine>) -> Option<Affine> {
        self.path_shift(e).map_or(pose, |path| path.around(pose, frame))
    }

    pub(super) fn turn(&self, e: u32) -> Turn {
        if self.poses.is_empty() {
            return Turn::STILL;
        }
        let Some(pose) = self.poses.get(&e) else { return Turn::STILL };
        let node = self.layout.tree.n(e);
        let [all, across, down] = pose.scale;
        let flips = pose.flips && node.has(bit::RTL) && !(self.native_loops && node.kind == Kind::StepSlider);
        let across = if flips { -across } else { across };
        let [x, y] = pose.offset;
        let offset = [if node.has(bit::MIRRORED) { -x } else { x }, y];
        Turn { scale: [all * across, all * down], angle: pose.rotation, offset }
    }

    #[inline(always)]
    pub(crate) fn shows_back(&self, e: u32, effects: &Effects) -> bool {
        effects.one_sided && self.movers.matrix(e, Some(effects)).is_some_and(|matrix| matrix.faces_away())
    }

    pub fn pivot(&self, e: u32, frame: Frame) -> [f64; 2] {
        let is_mirrored = self.layout.tree.n(e).has(bit::RTL);
        let anchor = self.effects.get(&e).and_then(|effects| effects.anchor);
        let [x, y] = anchor.map_or([0.5; 2], |anchor| anchor.unit(is_mirrored));
        [frame.x + frame.width * x, frame.y + frame.height * y]
    }

    pub(super) fn turned(&self, e: u32, turn: Turn, frame: Frame) -> Affine {
        turn.around(self.pivot(e, frame))
    }

    pub(super) fn fill_ink(&self, kind: Kind, paint: &Paint) -> (Ink, Option<Rgba>) {
        let theme = &self.theme;
        let shown = |ink: Ink| (ink, ink.shown().map(|ink| theme.rgba(ink)));
        match kind {
            _ if paint.has_state => shown(paint.background),
            Kind::TextField if self.fields.omits_plate() => (Ink::NONE, None),
            Kind::Circle | Kind::Rect => shown(paint.background.or(paint.foreground)),
            Kind::TextField | Kind::SearchField | Kind::TokenField => {
                (paint.background, crate::controls::field_display::surface(kind, paint.background, theme))
            }
            Kind::Divider
            | Kind::Slider
            | Kind::Progress
            | Kind::Toggle
            | Kind::Segments
            | Kind::StepSlider
            | Kind::RadialProgress => (Ink::NONE, None),
            _ => shown(paint.background),
        }
    }

    fn moves_switch(&self, e: u32, on: bool, into: &Scene) -> bool {
        let id = self.identity(e);
        into.changing_width
            || into.held_switch.is_some_and(|held| held.0 == id)
            || into.chosen_switches.iter().any(|chosen| chosen.0 == id)
            || !self.movers.loops().is_some_and(|time| into.toggle_positions.get(&id).is_some_and(|position| position.rests(on, time)))
    }

    fn swaps_sides(&self, e: u32) -> bool {
        self.layout.tree.n(e).has(bit::RTL)
            && (self.poses.is_empty() || !self.poses.get(&e).is_some_and(|pose| pose.flips))
    }

    pub(super) fn placed_sides(&self, e: u32, [top, trailing, bottom, leading]: [f64; 4]) -> [f64; 4] {
        if self.swaps_sides(e) { [top, leading, bottom, trailing] } else { [top, trailing, bottom, leading] }
    }

    fn corners(&self, e: u32, effects: &Effects) -> Option<Corners> {
        let mut corners = effects.corners?;
        if self.swaps_sides(e) {
            let [top_leading, top_trailing, bottom_trailing, bottom_leading] = corners.radii;
            corners.radii = [top_trailing, top_leading, bottom_leading, bottom_trailing];
        }
        Some(corners)
    }

    pub(super) fn model(&self, e: u32, kind: Kind, paint: &Paint, effects: &Effects, frame: Frame) -> Shown {
        let half = frame.width.min(frame.height).max(0.0) / 2.0;
        let (ink, color) = self.fill_ink(kind, paint);
        let edge = (paint.border > 0.0).then(|| self.theme.color(paint.border_ink, "separator"));
        let corners = self.corners(e, effects);
        let shadow = effects.shadow.map(|shadow| ShownShadow {
            ink: shadow.ink,
            opacity: f64::from(shadow.opacity as f32),
            radius: shadow.radius,
            offset: shadow.offset,
            follows_content: shadow.follows_content,
        });
        Shown {
            frame,
            grown: 0.,
            opacity: paint.opacity,
            turn: self.turn(e),
            radii: match corners {
                Some(corners) => corners.fitted(frame.width, frame.height),
                None => [paint.radius.clamp(0.0, half); 4],
            },
            smooth_corners: corners.is_some_and(|corners| corners.smooth),
            fill: Tone { ink, color, has_state: paint.has_state },
            border: paint.border,
            edge: Tone { ink: paint.border_ink, color: edge, has_state: false },
            shadow,
            blur: None,
            spacing: None,
            trim: None,
            line_width: None,
            phase: None,
            shadow_opacity: None,
            window: None,
            reveal: None,
        }
    }

    pub fn presentation(&self, e: u32) -> (Shown, bool, bool, Option<f64>, Option<&str>, Option<(&str, f64)>) {
        let node = self.layout.tree.n(e);
        let shown = self.movers.shown(e).unwrap_or_else(|| {
            let effects = self.effects.get(&e).map(Arc::as_ref).unwrap_or(Effects::empty());
            self.model(e, node.kind, &self.paints[e as usize], effects, self.layer(e, node.frame))
        });
        let side = self.movers.moving_sides(e).and_then(|sides| sides.inside(shown.frame).next().map(|f| f.height));
        let mask = self.movers.keyed_path(e).and_then(|data| {
            let mut mask = self.mask_operand(e)?.clone();
            self.movers.apply_mask(e, &mut mask);
            let MaskOperand::Path { trim: Some([_, end]), .. } = mask else { return None };
            Some((data.as_ref(), end))
        });
        (shown, self.movers.covers(e), self.movers.moves(e), side, self.movers.shown_path(e).map(AsRef::as_ref), mask)
    }

    pub fn shown(&mut self, e: u32, stage: &Stage) -> (Shown, bool) {
        let node = self.layout.tree.n(e);
        let (kind, frame) = (node.kind, self.layer(e, node.frame));
        let effects = self.effects.get(&e).cloned();
        let model = self.model(e, kind, &self.paints[e as usize], effects.as_deref().unwrap_or(Effects::empty()), frame);
        let mut shown = model;
        let moved = self.moving_with(e, kind, effects.as_deref(), &mut shown, stage);
        if moved.active {
            (shown, moved.running)
        } else {
            (model, false)
        }
    }

    fn moved(&mut self, e: u32, kind: Kind, own: Frame, scope: &Scope, wake: &mut Option<f64>) -> Option<Shown> {
        let mut effects = self.effects.get(&e);
        if self.movers.is_timed && (effects.is_some_and(|effects| effects.timing().is_some()) || self.movers.clocks.holds(e)) {
            self.follow_timing(e);
            effects = self.effects.get(&e);
        }
        let motions = effects.and_then(|effects| effects.motions.as_ref());
        if motions.is_none() && !self.movers.covers(e) {
            return None;
        }
        let stage = scope.stage().or_else(|| motions?.scrub.map(|_| Stage::at(0.0)))?;
        let is_free = motions.is_none_or(|motions| motions.scrub.is_none());
        if stage.rests && is_free {
            self.movers.visit(e, true);
            return None;
        }
        let effects = effects.cloned();
        let fx_ref = effects.as_deref();
        self.movers.hands_loops = self.native_loops
            && !self.movers.shows_exits
            && fx_ref
                .and_then(|fx| fx.motions.as_ref()?.keyframes.as_ref())
                .is_some_and(|keys| keys.plays_plainly() && (!keys.turns() || fx_ref.is_none_or(|fx| fx.matrix().is_none())))
            && !self.movers.clocks.above(&self.layout.tree, e)
            && self.stands_free(e, fx_ref, own, scope);
        let mut shown = self.model(e, kind, &self.paints[e as usize], fx_ref.unwrap_or(Effects::empty()), own);
        let offset = shown.turn.offset;
        let moved = self.moving_with(e, kind, fx_ref, &mut shown, &stage);
        if matches!(kind, Kind::Image | Kind::Media) {
            let target = Frame { x: own.x + scope.origin[0] + offset[0], y: own.y + scope.origin[1] + offset[1], ..own };
            let visible = || self.path_shift(e).and_then(|path| path.around(None, target)).map_or(target, |pose| pose.bounds(target));
            if (!moved.active || (own.width, own.height) == (shown.frame.width, shown.frame.height) || touches_margin(visible(), scope.clip, CULL_MARGIN))
                && let Some(motion) = self.movers.motions.get_mut(&e)
            {
                motion.picture_size = [own.width, own.height];
            }
        }
        let free_window = is_free && (!moved.active || shown.window.is_none());
        self.movers.restless += usize::from(!free_window || !moved.rests);
        if !moved.active {
            return None;
        }
        if self.native_loops && is_free && moved.wake.is_some() && self.single_plane(e, 0) && self.movers.lag == 0. && self.movers.tail == 0.
            && scope.physics().is_none() && scope.cube().is_none() && !self.movers.clocks.above(&self.layout.tree, e)
            && fx_ref.is_none_or(|fx| fx.tilt().is_none() && fx.scroll_path().is_none() && fx.matrix().is_none())
        {
            let model = self.model(e, kind, &self.paints[e as usize], fx_ref.unwrap_or(Effects::empty()), own);
            let bare = is_plain(kind) && self.is_bare_fill(e) && !self.paints[e as usize].clips;
            let stroked = self.effects.get(&e).is_some_and(|fx| fx.path().is_some() && fx.glass().is_none());
            let alpha = model.shadow.map_or(1., |shadow| self.color(shadow.ink, Named::Black)[3]);
            let plain_border = is_plain(kind) && !self.paints[e as usize].clips
                && fx_ref.is_none_or(|fx| fx.sides().is_none() && fx.path().is_none() && !fx.strokes_border(kind) && fx.glass().is_none());
            let glass = fx_ref.is_some_and(|fx| fx.glass().is_some());
            let container = matches!(kind, Kind::ZStack | Kind::VStack | Kind::HStack)
                && model.border <= 0. && model.fill.color.is_none() && model.shadow.is_none()
                && (fx_ref.is_none_or(Effects::only_motions) || glass && self.layout.tree.n(e).kids.count == 0);
            let framed = glass || self.paints[e as usize].clips;
            if self.movers.motions.get_mut(&e).is_some_and(|motion| motion.hand_over(kind, bare, container, framed, stroked, &model, alpha, plain_border)) {
                self.movers.projected_elements.push(e);
                self.movers.read_time = stage.time;
                return Some(model);
            }
        }
        if let Some(again) = moved.wake
            && wake.is_none_or(|old| again < old)
            && !(moved.only_repeats && self.quiet_repeat(e, kind, own, scope))
            && !(kind == Kind::Spacer && is_free && self.quiet_spacer(e, own, scope))
        {
            *wake = Some(again);
        }
        Some(shown)
    }

    fn single_plane(&self, e: u32, depth: usize) -> bool {
        depth < 128 && self.layout.tree.children(e).iter().all(|&child| {
            !self.paints[child as usize].separate_plane && self.single_plane(child, depth + 1)
        })
    }

    fn stands_free(&self, e: u32, effects: Option<&Effects>, own: Frame, scope: &Scope) -> bool {
        scope.physics().is_none()
            && scope.cube().is_none()
            && effects.is_some_and(|fx| fx.tilt().is_none() && fx.soft().is_none())
            && !self.is_in_space(e)
            && self.entrances.pose(e).is_none()
            && self.matching.arriving_frame(e).is_none()
            && self.row_flight(e).is_none()
            && self.tab_pose(e, own, None).is_none()
            && self.tab_press(e, own, None).is_none()
            && !self.matching.names().any(|named| self.is_around(e, named))
    }

    fn is_around(&self, e: u32, mut inner: u32) -> bool {
        while inner != e && inner != NIL {
            inner = self.layout.tree.n(inner).parent;
        }
        inner == e
    }

    fn is_in_space(&self, mut e: u32) -> bool {
        let tree = &self.layout.tree;
        while e != NIL {
            if tree.n(e).kind == Kind::Scene3D {
                return true;
            }
            e = tree.n(e).parent;
        }
        false
    }

    fn keeps_opacity_layer(&self, e: u32, kind: Kind) -> bool {
        self.native_loops && kind == Kind::Rect && self.layout.tree.n(e).name != NIL
            && self.paints[e as usize].opacity == 0. && self.layout.tree.n(e).kids.count == 0
    }

    fn quiet_spacer(&self, e: u32, own: Frame, scope: &Scope) -> bool {
        if own.width != 0. || own.height != 0. || self.layout.tree.n(e).kids.count != 0 {
            return false;
        }
        let Some(fx) = self.effects.get(&e) else { return false };
        let Some(motion) = self.movers.motions.get(&e) else { return false };
        let Some(keys) = motion.playing().map(|track| &track.source) else { return false };
        fx.only_motions() && !motion.lent && !motion.has_running_tracks()
            && keys.is_only_numbers() && keys.plays_plainly() && !keys.animates_size() && !keys.paints()
            && !self.movers.clocks.above(&self.layout.tree, e) && self.stands_free(e, Some(fx), own, scope)
    }

    fn quiet_repeat(&self, e: u32, kind: Kind, own: Frame, scope: &Scope) -> bool {
        if scope.physics().is_some()
            || self.movers.clocks.above(&self.layout.tree, e)
            || self.entrances.affects_reach(e)
            || self.matching.arriving_frame(e).is_some()
            || self.row_flight(e).is_some()
        {
            return false;
        }
        if self.cycle_is_far(e, scope.visible_clip(), scope.origin) {
            return true;
        }
        let paint = &self.paints[e as usize];
        let effects = self.effects.get(&e);
        if effects.is_some_and(|fx| self.shows_back(e, fx)) {
            return true;
        }
        let keys = effects.and_then(|fx| fx.motions.as_ref()?.keyframes.as_ref());
        if paint.opacity <= UNSEEN && !self.keeps_opacity_layer(e, kind) && !keys.is_some_and(|k| k.animates_opacity()) && effects.is_none_or(|fx| fx.scroll_path().is_none()) {
            return true;
        }
        let leaf = self.layout.tree.n(e).kids.count == 0;
        let animates_size = keys.is_some_and(|k| k.animates_size());
        if empty(own)
            && !animates_size
            && effects.is_none_or(|fx| fx.path().is_none() && fx.shadow.is_none() && fx.plain_shadow <= 0.0)
            && (leaf || (paint.clips && self.clips_children(e, kind)))
        {
            return true;
        }
        if !leaf || !is_plain(kind) {
            return false;
        }
        let has_fill = paint
            .background
            .shown()
            .is_some_and(|ink| self.theme.rgba(ink)[3] > 0.0)
            || (matches!(kind, Kind::Circle | Kind::Rect)
                && paint
                    .foreground
                    .shown()
                    .is_some_and(|ink| self.theme.rgba(ink)[3] > 0.0));
        let has_border = paint.border > 0.0
            && self.color(paint.border_ink, Named::Separator)[3] > 0.0;
        let has_keyed_paint = keys.is_some_and(|k| k.paints());
        let has_effect_paint = effects.is_some_and(|fx| fx.paints_self());
        !has_fill && !has_border && !has_keyed_paint && !has_effect_paint
    }

    fn shows_blank(&self, e: u32, kind: Kind, frame: Frame, clip: Frame) -> bool {
        if kind == Kind::Media && self.draws_below > 0. && frame.height == 0. && frame.width > 0. {
            return touches_margin(frame, clip, 0.);
        }
        kind == Kind::Text && empty(frame) && touches_margin(frame, clip, 0.)
            && if self.native_loops {
                matches!(self.watched.get(&e), Some(super::Watched::Text { style, .. }) if !style.is_empty() && style.as_ref() != "stream")
            } else {
                self.text_morphing() && self.text_morph(e).is_some() || self.counters.holds(e)
            }
    }

    pub fn mask_operand(&self, element: u32) -> Option<&MaskOperand> {
        self.effects.get(&element)?.mask()
    }

    fn hosts_emitter(&self, kind: Kind, emitter: &super::sparks::Emitter) -> bool {
        self.native_loops && kind == Kind::Particles && (self.hosts_emitters.is_some() || self.limits.samples && !self.limits.draws_pins && emitter.loops_image())
    }

    /// Under an effect budget nothing but the host emits: particles on any other view stay undrawn.
    fn draws_emitter(&self, kind: Kind, emitter: &super::sparks::Emitter) -> bool {
        !(self.native_loops && self.hosts_emitters.is_some()) && !self.hosts_emitter(kind, emitter)
    }

    pub fn meter_needs_host(&self, element: u32) -> bool {
        self.effects.get(&element).and_then(|fx| fx.radial()).is_some_and(|meter| meter.uses_host_mask())
    }

    pub fn sprite_particles(&self, element: u32) -> bool {
        self.effects.get(&element).and_then(|fx| fx.emitter()).is_some_and(|emitter| emitter.is_sprite())
    }

    pub(crate) fn covered_for_picture(&self, element: u32, scene: Option<&Scene>) -> bool {
        self.covers_words(element) || self.effects.get(&element).and_then(|fx| fx.dust()).is_some_and(|dust| {
            dust.shown() > 0. || scene.and_then(|s| s.dusts.get(&self.identity(element))).is_some_and(|fade| fade.moves)
        })
    }

    pub fn draws_particles(&self, element: u32) -> bool {
        self.effects.get(&element).is_some_and(|fx| {
            fx.dust().is_some() || fx.emitter().is_some_and(|emitter| self.draws_emitter(self.layout.tree.n(element).kind, emitter))
        })
    }

    pub fn tinted_blur_panel(&self, element: u32, shell: Shell, scene: &Scene) -> Option<(Shell, Option<Step>, Rgba, Option<Rgba>)> {
        let glass = self.effects.get(&element)?.glass()?;
        let panel = glass.shell(shell);
        let (shadow, fill) = self.flat_coat(scene, glass, panel);
        Some((panel, shadow, fill, glass.border.then(|| flat_border(glass.dark))))
    }

    fn flat_coat(&self, scene: &Scene, glass: super::GlassStyle, shell: Shell) -> (Option<Step>, Rgba) {
        let shadow = glass.shadow.then_some(Step::Shadow { shell, offset: [0., 1.], radius: 6., color: [0., 0., 0., 0.12] });
        let fill = glass.tint.filter(|c| glass.force_blur && glass.custom_tint && c[3] >= 1.).unwrap_or_else(||
            super::glass_fill(&self.theme, glass.dark, scene.glass_tint(glass), glass.strength, scene.reduced_transparency));
        (shadow, fill)
    }

    pub fn plays_keyframes(&self, element: u32, time: f64) -> bool {
        if self.pauses_loops(element) { return false; }
        if let Some(track) = self.movers.motions.get(&element).and_then(|motion| motion.playing()) {
            return !track.is_still() && !track.is_paused() && !track.is_past(time);
        }
        self.effects.get(&element).and_then(|fx| fx.motions.as_ref()?.keyframes.as_ref())
            .is_some_and(|track| track.loops_forever() && !track.is_constant())
    }

    pub fn ring_fraction(&self, scene: &Scene, element: u32) -> Option<f64> {
        Some(scene.rings.get(self.identity(element))?.fraction())
    }

    pub fn progress_ring(&self, scene: &Scene, element: u32, bounds: Frame) -> Option<([f64; 5], Rgba, [f64; 4])> {
        let ring = self.effects.get(&element)?.ring()?;
        let paint = self.paints.get(element as usize)?;
        let [radius, width, target] = ring.geometry(bounds);
        let [from, duration] = scene.rings.get(self.identity(element))?.ramp();
        Some(([radius, width, target, from, duration], self.theme.color(paint.foreground.or(paint.tint), "accent"), super::infinite::TURN))
    }

    pub fn segment_plate(&self, element: u32) -> Option<Rgba> {
        let extra = self.effects.get(&element)?.extra.as_deref()?;
        if !extra.implicit_segment_panel && (extra.segments.is_none() || extra.backdrop.is_none()) {
            return None;
        }
        let paint = self.paints.get(element as usize)?;
        Some(self.theme.color(paint.background, "surface"))
    }

    pub fn is_bare_fill(&self, element: u32) -> bool {
        self.layout.tree.nodes.get(element as usize).is_some_and(|node| node.kids.count == 0)
            && self.paints.get(element as usize).is_some_and(|paint| paint.border <= 0.)
            && self.effects.get(&element).is_none_or(|fx| {
                fx.shadow.is_none() && fx.plain_shadow <= 0. && fx.path().is_none() && fx.sides().is_none()
                    && !fx.has_gradient && fx.backdrop().is_none() && fx.glass().is_none() && fx.shader().is_none() && fx.mixing.is_none()
                    && fx.emitter().is_none() && !fx.loses_particles && !matches!(fx.missing, key::BACKDROP | key::PARTICLES)
            })
    }

    pub fn mask_frame(&self, owner: u32) -> Option<Frame> {
        let children = self.layout.tree.children(owner).iter();
        children.copied().find(|&child| self.paints[child as usize].masks).map(|mask| self.layout.tree.n(mask).frame)
    }

    pub fn is_bare_stroke_fill(&self, element: u32) -> bool {
        self.is_bare_fill(element)
            && self.movers.shown(element).is_none_or(|shown| shown.border <= 0. && shown.shadow.is_none())
    }

    pub fn bends_bottom(&self, element: u32) -> bool {
        self.effects.get(&element).is_some_and(|fx| fx.bends_bottom)
    }

    pub fn moves_blur(&self, element: u32) -> bool {
        self.movers.moves_blur(element)
    }

    pub fn has_scroll_path(&self, element: u32) -> bool {
        self.effects.get(&element).is_some_and(|fx| fx.scroll_path().is_some())
    }

    pub fn has_path(&self, element: u32) -> bool {
        self.effects.get(&element).is_some_and(|fx| fx.path().is_some())
    }

    pub fn has_wallpaper(&self, element: u32) -> bool {
        self.effects.get(&element).is_some_and(|fx| fx.wallpaper().is_some())
    }

    fn paints_layer(&self, e: u32, kind: Kind, frame: Frame) -> bool {
        let Some(paint) = self.paints.get(e as usize) else { return true };
        self.dynamic_layer(e) || paint.background != Ink::NONE || paint.clips || paint.opacity < 1. || paint.border > 0.
            || paint.depth != 0. || self.posed(e, frame).is_some()
            || self.effects.get(&e).is_some_and(|fx| {
                fx.shadow.is_some() || fx.gradient.is_some() || fx.glass().is_some() || fx.cube().is_some() ||
                fx.mask().is_some() || fx.mixing.is_some() || fx.blur > 0. ||
                fx.motions.as_ref().is_some_and(|m| m.duration > 0. || m.color.is_some() || m.keyframes.is_some())
            })
            || self.watched.contains_key(&e)
            || self.entrances.affects_reach(e) || self.entrances.pose(e).is_some()
            || matches!(kind, Kind::Scroll | Kind::HScroll | Kind::Button)
    }

    pub(super) fn layer_base(&self, element: u32, mut base: [f64; 2]) -> [f64; 2] {
        let tree = &self.layout.tree;
        let mut e = tree.n(element).parent;
        for _ in 0..MAX_DEPTH {
            let Some(node) = tree.nodes.get(e as usize) else { break };
            if !node.kind.transparent() {
                if self.paints_layer(e, node.kind, node.frame) { break }
                base[0] -= node.frame.x;
                base[1] -= node.frame.y;
            }
            e = node.parent;
        }
        base
    }

    pub fn is_fractional(&self, element: u32) -> bool {
        self.layout.tree.nodes.get(element as usize).is_some_and(|node| {
            self.layout.tree.styles.has_fractional()
                && self.layout.tree.style(element).has(flag::FRACTIONAL)
                && self.needs_layer(element, node.kind, node.frame)
        })
    }

    pub fn has_leaf_border_sides(&self, element: u32) -> bool {
        self.layout.tree.nodes.get(element as usize).is_some_and(|node| node.kids.count == 0)
            && self.effects.get(&element)
                .is_some_and(|effects| effects.sides().is_some() && effects.path().is_none())
    }

    pub fn element_needs_layer(&self, element: u32) -> bool {
        self.layout.tree.nodes.get(element as usize).is_some_and(|node| self.needs_layer(element, node.kind, node.frame))
    }

    fn needs_layer(&self, e: u32, kind: Kind, frame: Frame) -> bool {
        kind.needs_layer(|| self.paints_layer(e, kind, frame))
    }

    /// How far the painter moves what lies inside scrolling views to put their offsets on whole pixels.
    pub(crate) fn scroll_slack(&self, element: u32, grid: Grid) -> [f64; 2] {
        let (tree, pixels) = (&self.layout.tree, grid.density());
        let mut slack = [0.; 2];
        if !(pixels > 0.) {
            return slack;
        }
        let mut e = tree.nodes.get(element as usize).map_or(NIL, |node| node.parent);
        for _ in 0..MAX_DEPTH {
            let Some(node) = tree.nodes.get(e as usize) else { break };
            if matches!(node.kind, Kind::Scroll | Kind::HScroll) {
                let offset = tree.offset(e);
                for (at, value) in [offset.x, offset.y].into_iter().enumerate() {
                    if (value * pixels).is_finite() {
                        slack[at] += value - (value * pixels).round() / pixels;
                    }
                }
            }
            e = node.parent;
        }
        slack
    }

    pub fn content_base(&self, element: u32) -> [f64; 2] {
        let tree = &self.layout.tree;
        let mut origin = [0.; 2];
        let mut e = tree.n(element).parent;
        for _ in 0..MAX_DEPTH {
            let Some(node) = tree.nodes.get(e as usize) else { break };
            if !node.kind.transparent() {
                let offset = tree.offset(e);
                origin[0] += node.frame.x - offset.x;
                origin[1] += node.frame.y - offset.y;
            }
            e = node.parent;
        }
        self.layer_base(element, origin)
    }

    pub fn element_origin(&self, element: u32) -> [f64; 2] {
        let tree = &self.layout.tree;
        let mut origin = [0.; 2];
        let mut e = element;
        for _ in 0..MAX_DEPTH {
            let Some(node) = tree.nodes.get(e as usize) else { break };
            if !node.kind.transparent() {
                origin[0] += node.frame.x;
                origin[1] += node.frame.y;
            }
            e = node.parent;
        }
        origin
    }

    pub fn seen_middle(
        &self,
        element: u32,
        session: &crate::session::Session<'_>,
        scene: Option<&Scene>,
    ) -> Option<[f64; 2]> {
        let tree = &self.layout.tree;
        let identity = |e| {
            session
                .instances()
                .get(self.instance_of(e) as usize)
                .map(|instance| instance.identity)
        };
        let posed = |e, at: [f64; 2]| {
            let frame = tree.n(e).frame;
            let pose = match scene.and_then(|scene| scene.body_pose(identity(e)?)) {
                Some([x, y, cos, sin]) => {
                    let turn = Turn {
                        offset: [x, y],
                        angle: sin.atan2(cos).to_degrees(),
                        ..self.turn(e)
                    };
                    Some(self.turned(e, turn, frame))
                }
                None => self.posed(e, frame),
            };
            pose.map_or(at, |pose| pose.applied(at))
        };
        let own = tree.nodes.get(element as usize)?.frame;
        let mut at = posed(element, [own.x + own.width / 2., own.y + own.height / 2.]);
        let mut e = tree.n(element).parent;
        for _ in 0..MAX_DEPTH {
            let Some(node) = tree.nodes.get(e as usize) else {
                break;
            };
            if let Some([x, y, zoom]) = scene.and_then(|scene| scene.body_camera(identity(e)?)) {
                at = [x + at[0] * zoom, y + at[1] * zoom];
            }
            if !node.kind.transparent() {
                let offset = tree.offset(e);
                at = posed(
                    e,
                    [
                        node.frame.x + at[0] - offset.x,
                        node.frame.y + at[1] - offset.y,
                    ],
                );
            }
            e = node.parent;
        }
        at.iter()
            .all(|side| (*side as f32).is_finite())
            .then_some(at)
    }

    pub fn snapped_frame(&self, element: u32, frame: Frame, scale: f64) -> Option<Frame> {
        let tree = &self.layout.tree;
        let node = tree.nodes.get(element as usize)?;
        if tree.style(element).has(flag::FRACTIONAL)
            || self.movers.shown(element).is_some()
            || !self.needs_layer(element, node.kind, node.frame)
        {
            return None;
        }
        let mut lead = [0.; 2];
        let mut e = node.parent;
        for _ in 0..MAX_DEPTH {
            let Some(parent) = tree.nodes.get(e as usize) else { break };
            if !parent.kind.transparent() {
                if self.needs_layer(e, parent.kind, parent.frame) {
                    break;
                }
                lead[0] += parent.frame.x;
                lead[1] += parent.frame.y;
            }
            e = parent.parent;
        }
        let snap = |v: f64| (v * scale).round() / scale;
        let left = node.frame.x + lead[0];
        let top = node.frame.y + lead[1];
        let right = left + node.frame.width;
        let bottom = top + node.frame.height;
        let (sl, st, sr, sb) = (snap(left), snap(top), snap(right), snap(bottom));
        Some(Frame {
            x: frame.x + (sl - left),
            y: frame.y + (st - top),
            width: (sr - sl).max(0.),
            height: (sb - st).max(0.),
        })
    }

    fn path_anchors(&self, element: u32, kind: Kind) -> bool {
        kind == Kind::Spinner || self.has_path(element)
    }

    pub fn fractional_origin(&self, element: u32, origin: [f64; 2]) -> Option<[f64; 2]> {
        let tree = &self.layout.tree;
        let node = tree.nodes.get(element as usize)?;
        if !self.is_fractional(element) {
            return None;
        }
        self.paints.get(element as usize)?;
        let own = if self.path_anchors(element, node.kind) {
            node.frame
        } else {
            self.movers.shown(element).map_or_else(|| self.layer(element, node.frame), |shown| shown.frame)
        };
        let mut base = [origin[0] - own.x, origin[1] - own.y];
        let mut e = node.parent;
        for _ in 0..MAX_DEPTH {
            let Some(parent) = tree.nodes.get(e as usize) else { break };
            if !parent.kind.transparent() {
                let paint = self.paints.get(e as usize)?;
                let shares_origin = tree.style(e).has(flag::FRACTIONAL) && !paint.clips && self.posed(e, parent.frame).is_none();
                if !shares_origin && self.paints_layer(e, parent.kind, parent.frame) {
                    break;
                }
                base[0] -= parent.frame.x;
                base[1] -= parent.frame.y;
            }
            e = parent.parent;
        }
        Some(base)
    }

    pub(super) fn stands_between_pixels(&self, element: u32, own: Frame, scale: f64) -> bool {
        let frame = self.layer(element, own);
        self.fractional_origin(element, [frame.x, frame.y]).is_some_and(|[x, y]| {
            let shown = self.posed(element, frame).map_or(frame, |pose| pose.bounds(frame));
            off_grid(shown, scale) || off_grid(Frame { x, y, width: 0., height: 0. }, scale)
        })
    }

    pub fn gradient_space(&self, element: u32) -> Option<(&str, usize, Option<f64>)> {
        Some(self.effects.get(&element)?.spaced()?.binding())
    }

    pub fn gradient_paint(&self, element: u32, stops: &mut Vec<[f64; 5]>) -> Option<(Shape, Vec<[f64; 7]>)> {
        let shades = self.effects.get(&element)?.gradient.as_ref()?;
        let mut keyed = Vec::new();
        if self.movers.keyed_stops(element, shades, &self.theme, &mut keyed).is_some() {
            stops.extend(keyed.into_iter().map(|(at, [r, g, b, a])| [at, r, g, b, a]));
        } else {
            stops.extend(shades.stops.iter().map(|&(at, ink)| {
                let [r, g, b, a] = self.theme.color(ink, "clear");
                [at, r, g, b, a]
            }));
        }
        let shape = match shades.shape {
            Shape::Conic { center, angle } => Shape::Conic { center, angle: self.movers.keyed_angle(element).unwrap_or(angle) },
            shape => shape,
        };
        let rows = self.movers.looped(element).map_or_else(Vec::new, |motion| motion.gradient_rows(shades, &self.theme));
        Some((shape, rows))
    }

    pub fn moves(&self, element: u32) -> bool {
        self.movers.shown(element).is_some()
    }

    pub fn moving_mask(&self, element: u32) -> Option<super::rect_mask::Window> {
        let shown = self.movers.shown(element)?;
        let window = shown.window?;
        Some(super::rect_mask::Window { smooth: Some(window.smooth.unwrap_or(shown.corners().smooth)), ..window })
    }

    pub(super) fn panel_scene(&self, root: u32, grid: Grid) -> Option<(Size, Scene)> {
        if !self.layout.tree.is_live(root) || !self.layout.tree.style(root).has(flag::PANEL3D) {
            return None;
        }
        let frame = self.layout.tree.n(root).frame;
        let size = Size { width: frame.width, height: frame.height };
        let mut drawing = Scene { reduced_transparency: self.reduces_transparency, ..Scene::default() };
        let pass = Pass { viewport: None, includes: None, stage: None, answers: self.answers.targets(), grid, presenting: false, transforms: true, signs: self.signs.shows() };
        let scope = Scope { pass: &pass, rare: None, clip: Frame { x: 0., y: 0., ..frame }, origin: [-frame.x, -frame.y], ink: Ink::NONE };
        Traversal::Displayed(self).compose(root, &scope, &mut drawing);
        drawing.is_complete().then_some((size, drawing))
    }

    pub fn texture_source(&self, consumer: u32, id: &str) -> Option<u32> {
        let (name, root) = (crate::layout::page::label(id)?, self.root());
        let source = if root == NIL { None } else { self.named_within(root, name, 0) }?;
        let is_open = |e: u32| {
            e != consumer && !self.layout.tree.style(e).has(flag::HIDDEN)
                && !self.effects.get(&e).is_some_and(|effects| effects.guarded)
        };
        let mut e = source;
        while e != NIL {
            if !is_open(e) {
                return None;
            }
            e = self.layout.tree.n(e).parent;
        }
        (!self.layout.tree.n(source).kind.transparent() && self.shows_all(source, consumer, 0)).then_some(source)
    }

    fn named_within(&self, e: u32, name: u32, depth: usize) -> Option<u32> {
        let tree = &self.layout.tree;
        if tree.n(e).name == name {
            return Some(e);
        }
        if depth >= MAX_DEPTH {
            return None;
        }
        let chosen = (tree.n(e).kind == Kind::Fits).then(|| tree.chosen(e));
        let children = tree.children(e).iter().filter(|&&child| chosen.is_none_or(|chosen| self.holds(child, chosen)));
        children.copied().find_map(|child| self.named_within(child, name, depth + 1))
    }

    fn shows_all(&self, e: u32, consumer: u32, depth: usize) -> bool {
        depth < MAX_DEPTH && e != consumer && !self.effects.get(&e).is_some_and(|effects| effects.guarded)
            && self.layout.tree.children(e).iter().all(|&child| self.shows_all(child, consumer, depth + 1))
    }

    pub(super) fn element_scene(&self, source: u32, grid: Grid, viewport: Option<Size>, into: &mut Scene) -> Option<Size> {
        let frame = self.layer(source, self.layout.tree.n(source).frame);
        let size = viewport.unwrap_or(Size { width: frame.width, height: frame.height });
        into.clear();
        into.set_reduced_transparency(self.reduces_transparency);
        into.exits = Default::default();
        into.shown = None;
        let pass = Pass { viewport: None, includes: None, stage: None, answers: self.answers.targets(), grid, presenting: false, transforms: true, signs: self.signs.shows() };
        let origin = if viewport.is_some() { [0.; 2] } else { [-frame.x, -frame.y] };
        let clip = Frame { x: 0., y: 0., width: size.width, height: size.height };
        let scope = Scope { pass: &pass, rare: None, clip, origin, ink: self.inherited_ink(source, NIL, Ink::NONE) };
        Traversal::Displayed(self).compose_layer(source, &scope, viewport.is_none(), into);
        into.is_complete().then_some(size)
    }

    pub fn native_display_scene<'a>(&self, display: &'a super::Display, into: &'a mut Scene) -> Option<&'a Scene> {
        if let Some(scene) = display.drawing()
            && !scene.is_shielded()
            && (!scene.is_complete() || !scene.missing.iter().any(|&(e, key)| key == key::BACKDROP && self.displaces_backdrop(e)))
        {
            return Some(scene);
        }
        display.surface()?;
        into.native_loops = true;
        self.display_scene(display, into);
        into.native_loops = false;
        Some(into)
    }

    pub fn display_scene(&self, display: &super::Display, into: &mut Scene) -> bool {
        self.project_scene(display, into, None)
    }

    pub(super) fn project_scene(&self, display: &super::Display, into: &mut Scene, includes: Option<&dyn Fn(u32) -> bool>) -> bool {
        let Some((size, grid)) = display.surface() else { return false };
        into.clear();
        into.set_reduced_transparency(self.reduces_transparency);
        into.exits = Default::default();
        into.shown = None;
        if self.root() != NIL {
            let clip = Frame { x: 0., y: 0., width: size.width, height: size.height };
            let pass = Pass { viewport: None, includes, stage: None, answers: self.answers.targets(), grid, presenting: display.presenting, transforms: true, signs: self.signs.shows() };
            let scope = Scope { pass: &pass, rare: None, clip, origin: [0.; 2], ink: Ink::NONE };
            Traversal::Displayed(self).compose(self.root(), &scope, into);
        }
        into.is_complete() && display.is_complete()
    }
}

enum Traversal<'a> {
    Layout(&'a mut PageLayout),
    Displayed(&'a PageLayout),
}

enum PreMoved {
    Unchecked,
    Known(Option<Shown>),
}

impl std::ops::Deref for Traversal<'_> {
    type Target = PageLayout;
    fn deref(&self) -> &PageLayout {
        match self { Self::Layout(page) => page, Self::Displayed(page) => page }
    }
}

impl Traversal<'_> {
    fn scrolled(&self) -> Scrolled {
        self.movers.updates.scrolled
    }

    fn leave_shader(&mut self, e: u32) {
        if let Self::Layout(page) = self {
            page.movers.leave_shader(e);
        }
    }

    fn enter(&mut self, e: u32, stage: Option<Stage>, wake: &mut Option<f64>) -> [f64; 2] {
        match self {
            Self::Displayed(page) => page.movers.updates.slide(e),
            Self::Layout(page) => {
                let Some(stage) = stage else { return [0.0; 2] };
                if page.enter_scroll(e, &stage) {
                    *wake = Some(wake.map_or(FRAME, |wake| wake.min(FRAME)));
                }
                page.movers.updates.scrolled.slide
            }
        }
    }

    fn leave(&mut self, outer: Scrolled) {
        if let Self::Layout(page) = self {
            page.movers.updates.scrolled = outer;
        }
    }

    fn reaches_into(&mut self, e: u32, clip: Frame, origin: [f64; 2]) -> bool {
        let is_near = match self {
            Self::Layout(page) => page.reaches_into(e, clip, origin),
            Self::Displayed(page) => {
                if !page.layout.tree.n(e).has(bit::REACHED) { return true }
                let [left, top, right, bottom] = page.reaches[e as usize].sides.map(f64::from);
                let [x, y] = [clip.x - origin[0], clip.y - origin[1]];
                !(right < x || bottom < y || left > x + clip.width || top > y + clip.height)
            }
        };
        is_near || self.layout.tree.n(e).has(bit::ROAMS)
    }

    #[inline(always)]
    fn may_stir(&self, e: u32) -> bool {
        matches!(self, Self::Layout(page) if page.may_stir(e))
    }

    fn stirs(&mut self, e: u32) -> bool {
        match self {
            Self::Layout(page) => page.stirs(e),
            Self::Displayed(_) => false,
        }
    }

    fn moved(&mut self, e: u32, kind: Kind, own: Frame, scope: &Scope, wake: &mut Option<f64>) -> Option<Shown> {
        match self {
            Self::Layout(page) => page.moved(e, kind, own, scope, wake),
            Self::Displayed(page) => page.movers.shown(e),
        }
    }

    #[inline(always)]
    fn follow(&mut self, e: u32, scope: &Scope<'_>, into: &mut Scene) {
        if self.limits.draws_pins && let Some(pins) = &self.pin_scroll
            && let Some(&(fixed, motion)) = pins.tracks.get(&self.identity(e))
            && (!fixed || motion.is_some())
        {
            let level = into.open.len();
            let instance = self.instance_of(e);
            into.begin_pins(e, instance, pins.offset, motion, fixed);
            let clip = Frame { x: scope.clip.x, width: scope.clip.width, ..all_source() };
            self.compose(e, &Scope { clip, ..*scope }, into);
            into.pen(e, instance).close(level);
            return;
        }
        let naps = scope.cube().is_none()
            && match self {
                Self::Layout(page) => page.prepare_nap(e) && page.is_far(e, scope.clip, scope.origin),
                Self::Displayed(_) => false,
            };
        if naps {
            self.follow_mover(e, scope, into);
        } else {
            self.compose(e, scope, into);
        }
    }

    fn follow_mover(&mut self, e: u32, scope: &Scope<'_>, into: &mut Scene) {
        let visit = match self {
            Self::Layout(page) if scope.physics().is_none() && (scope.pinned().is_empty() || !page.has_inside(e, scope.pinned())) => {
                page.far_visit(e, scope.clip, scope.origin, into)
            }
            _ => None,
        };
        if let Some(None) = visit {
            return;
        }
        self.compose(e, scope, into);
        if let (Self::Layout(page), Some(Some(visit))) = (self, visit) {
            page.end_visit(e, visit, into);
        }
    }

    #[cold]
    fn compose_cut(&mut self, e: u32, (frame, track): (Frame, Option<super::Loop>), scope: &Scope<'_>, into: &mut Scene) {
        let Self::Layout(page) = self else { return };
        let outer = page.row_moves.cut.replace(e);
        let (above, instance) = (into.open.len(), page.instance_of(e));
        let mut pen = Pen { element: e, instance, unseen: false, into };
        let clip = if let Some(track) = track {
            pen.play(track, [0.; 2]);
            scope.clip
        } else { crossing(frame, scope.clip) };
        pen.open(Effect::Clip(Shell { frame, radii: [0.; 4], smooth: false }));
        self.compose(e, &Scope { clip, ..*scope }, into);
        Pen { element: e, instance, unseen: false, into }.close(above);
        if let Self::Layout(page) = self {
            page.row_moves.cut = outer;
        }
    }

    fn compose(&mut self, e: u32, scope: &Scope<'_>, into: &mut Scene) {
        if scope.transforms() && let Some(cut) = self.slid_cut(e, scope.origin) {
            return self.compose_cut(e, cut, scope, into);
        }
        let node = self.layout.tree.n(e);
        let (kind, own, leaf, name, bits) = (node.kind, node.frame, node.kids.count == 0, node.name, node.bits);
        if kind == Kind::Spinner {
            into.breaks += 1;
            into.last_spinner = into.breaks;
        }
        if self.layout.tree.style(e).has(flag::HIDDEN) {
            return;
        }
        if self.concealed.holds(e) {
            if self.concealed.airborne.contains(&e) {
                into.airborne_poses.push((e, scope.physics(), scope.transform()));
            }
            return;
        }
        if into.commands.len() >= MAX_LAYERS || into.depth >= MAX_DEPTH {
            into.overflow = true;
            return;
        }
        let reach_clip = scope.reach();
        let reaches = if bits & bit::REACHED != 0 {
            bits & bit::ROAMS != 0 || {
                let [left, top, right, bottom] = self.reaches[e as usize].sides;
                let [x, y] = [reach_clip.x - scope.origin[0], reach_clip.y - scope.origin[1]];
                !(f64::from(right) < x || f64::from(bottom) < y || f64::from(left) > x + reach_clip.width || f64::from(top) > y + reach_clip.height)
            }
        } else {
            self.reaches_into(e, reach_clip, scope.origin)
        };
        if !reaches
            && scope.cube().is_none()
            && (!scope.transforms() || !self.entrances.affects_reach(e))
            && !self.tabs.shows(e)
            && !(empty(own) && !self.watched.is_empty() && self.watched.contains_key(&e))
            && !(empty(own) && into.exits.leaves_from(e))
        {
            if scope.stage().is_some() && self.may_stir(e) {
                let [left, top, right, bottom] = self.reaches[e as usize].sides;
                if left <= right && top <= bottom {
                    let near = !empty(reach_clip) && {
                        let [x, y] = [reach_clip.x - scope.origin[0], reach_clip.y - scope.origin[1]];
                        !(f64::from(right) < x - CULL_MARGIN
                            || f64::from(bottom) < y - CULL_MARGIN
                            || f64::from(left) > x + reach_clip.width + CULL_MARGIN
                            || f64::from(top) > y + reach_clip.height + CULL_MARGIN)
                    };
                    if near || !self.movers.is_settled {
                        into.breaks += 1;
                        if near {
                            self.move_near(e, scope, into);
                        }
                    } else if self.stirs(e) {
                        into.breaks += 1;
                    }
                }
            }
            if into.records && !into.changing_width && !leaf
                && let Self::Layout(page) = self
                && page.reaches[e as usize].masked && keep::listing(&page.layout.tree, e).0
                && !page.layout.tree.n(e).has(bit::ROAMS)
            {
                let place = [Place::Clipped; 2];
                let view = [0.; 4];
                let index = if into.keeps && page.reaches[e as usize].scene_seen != NIL {
                    keep::keep_scene_subtree(page, e, scope, scope.grid().density(), scope.origin, view, place, into)
                } else { None };
                if let Some(index) = index.or_else(|| {
                    let mark = into.snapshot_mark(&page.movers);
                    into.finish_mark(&page.movers, e, &mark, scope.ink, scope.origin, view, place, true)
                }) {
                    page.reaches[e as usize].scene_seen = index;
                }
            }
            return;
        }
        let roams = if bits & bit::REACHED != 0 { bits & bit::ROAMS != 0 } else { self.layout.tree.n(e).has(bit::ROAMS) };
        let is_settled = !roams || self.movers.may_rest();
        into.breaks += usize::from(!is_settled);
        let mut tracked = None;
        let outer = (into.records, into.keeps);
        let (row, child) = if into.records && !leaf && !kind.transparent() {
            keep::listing(&self.layout.tree, e)
        } else {
            (false, false)
        };
        let (retained, replayed, start) = (into.retained_rows, into.replayed_rows, into.commands.len());
        let (restless, breaks) = (self.movers.restless, into.breaks);
        if !leaf
            && let Self::Layout(page) = self
            && (into.records || into.keeps)
            && is_settled
            && scope.rare.is_none_or(|rare| {
                rare.cube.is_none()
                    && rare.physics.is_none()
                    && !rare.shift.is_some_and(|shift| shift.is_uneven)
                    && (!kind.transparent() || rare.chosen.is_none() && (rare.pinned.is_empty() || !page.has_inside(e, rare.pinned)))
            })
            && (!page.only_wraps(e, kind) || kind == Kind::Group && into.has_saved_row(page, e))
        {
            let &Reach { sides, drawn, still, scene_seen, .. } = page.reached(e, 0);
            let [sides, drawn] = if roams { [still; 2] } else { [sides, drawn] }.map(|sides| sides.map(f64::from));
            let content = if kind.transparent() { scope.origin } else { [scope.origin[0] + own.x, scope.origin[1] + own.y] };
            let vx = scope.clip.x - scope.origin[0];
            let vy = scope.clip.y - scope.origin[1];
            let view = [vx, vy, vx + scope.clip.width, vy + scope.clip.height];
            let place = [0, 1].map(|at| Place::of([sides, drawn].map(|sides| [sides[at], sides[at + 2]]), [view[at], view[at + 2]]));
            let (left, top) = (scope.clip.x - content[0], scope.clip.y - content[1]);
            let view = [left, top, left + scope.clip.width, top + scope.clip.height];
            if row && page.effects.get(&e).is_some_and(|fx| fx.matrix().is_some()) {
                into.breaks += 1;
                (into.records, into.keeps) = (false, false);
            } else if row && into.changing_width {
                into.resting_rows += 1;
            } else if into.keeps && scene_seen != NIL && let Some(index) = keep::keep_scene_subtree(page, e, scope, scope.grid().density(), content, view, place, into) {
                page.reaches[e as usize].scene_seen = index;
                return;
            } else if into.records {
                tracked = Some((into.snapshot_mark(&page.movers), content, view, place, row || child));
            }
        }
        self.compose_body(e, kind, own, leaf, name, scope, into);
        if row && into.records {
            if self.movers.restless == restless && into.breaks == breaks {
                into.replayed_rows = replayed;
            }
            if !is_settled && into.commands.len() > start && into.last_spinner <= breaks {
                into.retained_rows = retained;
                into.settling_rows += 1;
            }
        }
        (into.records, into.keeps) = outer;
        if let Some((ref mark, content, view, place, row)) = tracked
            && (row || !into.overflow && into.breaks == mark.breaks && self.movers.restless == mark.restless)
            && let Some(index) = into.finish_mark(&self.movers, e, mark, scope.ink, content, view, place, row)
            && let Self::Layout(page) = self
        {
            page.reaches[e as usize].scene_seen = index;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compose_body(&mut self, e: u32, kind: Kind, own: Frame, leaf: bool, name: u32, scope: &Scope<'_>, into: &mut Scene) {
        #[cfg(test)]
        into.visited.push(e);
        if let Self::Layout(page) = self && name != NIL && page.effects.has_tilts() {
            let frame = Frame { x: own.x + scope.origin[0], y: own.y + scope.origin[1], ..own };
            if page.tilts.point().is_some() {
                let aimed = if page.paints[e as usize].is_disabled { Frame::default() } else { frame };
                page.tilts.aim(name, aimed, scope.transform());
            }
            if into.shown.is_some() && let Some(inverse) = scope.transform().inverse() {
                into.tilt_named_boxes.push((name, PointerBox { frame, inverse }));
            }
        }
        let paint = &self.paints[e as usize];
        let has_effects = !self.effects.is_empty() && self.effects.get(&e).is_some();
        let transparent = kind.transparent();
        if !has_effects
            && paint.background.is_none()
            && !paint.clips && !paint.insets && paint.opacity == 1. && paint.border == 0.
            && matches!(self, Self::Layout(_))
            && (transparent || matches!(kind, Kind::HStack | Kind::VStack | Kind::ZStack | Kind::Spacer)
                || leaf && matches!(kind, Kind::Text | Kind::Image))
            && !(into.native_loops && paint.groups_transform)
            && scope.rare.is_none_or(|rare| !rare.shift.is_some_and(|shift| shift.is_uneven) && (rare.cube.is_none() || transparent))
            && !self.is_fractional(e)
            && (leaf || self.lists_children(e) && (transparent || !self.groups_depth(e)))
            && !self.movers.covers(e)
            && (!scope.answers().includes(e) || self.answers.look(e).is_none())
            && (!scope.signs() || self.signs.look(e).is_none())
            && !self.signs.light(e)
            && !self.tabs.shows(e) && self.tabs.element() != Some(e)
            && (!scope.transforms()
                || (self.poses.is_empty() || !self.poses.contains_key(&e))
                && (self.watched.is_empty() || !self.watched.contains_key(&e))
                && self.entrances.pose(e).is_none() && self.matching.transform(e).is_none()
                && (self.row_flights.is_empty() || self.row_flight(e).is_none()))
            && !into.exits.dresses(e)
            && (leaf || transparent || !self.groups_moving_row(e))
        {
            into.listed += usize::from(!leaf && !transparent);
            let ink = paint.foreground.or(scope.ink);
            let frame = Frame { x: own.x + scope.origin[0], y: own.y + scope.origin[1], ..own };
            if leaf {
                if matches!(kind, Kind::Text | Kind::Image) && !empty(frame)
                    && (!empty(crossing(frame, scope.clip)) || scope.presenting() && self.layout.tree.ink_in_range(e, frame, scope.clip))
                    || self.shows_blank(e, kind, frame, scope.clip)
                {
                    let mut pen = Pen { element: e, instance: self.instance_of(e), unseen: false, into };
                    self.put_content(e, kind, paint, None, frame, ink, scope.grid(), scope.clip, scope, &mut pen);
                }
            } else if !empty(scope.clip) {
                into.depth += 1;
                if transparent {
                    if ink == scope.ink {
                        self.show_children(e, kind, scope, into);
                    } else {
                        let inner = Scope { ink, ..*scope };
                        self.show_children(e, kind, &inner, into);
                    }
                } else if let Some(rare) = scope.rare && (rare.chosen.is_some() || rare.cube.is_some()) {
                    let cleared = ScopeRare { chosen: None, cube: None, ..*rare };
                    let inner = Scope { pass: scope.pass, rare: Some(&cleared), clip: scope.clip, origin: [frame.x, frame.y], ink };
                    self.show_children(e, kind, &inner, into);
                } else {
                    let inner = Scope { pass: scope.pass, rare: scope.rare, clip: scope.clip, origin: [frame.x, frame.y], ink };
                    self.show_children(e, kind, &inner, into);
                }
                into.depth -= 1;
            }
            return;
        }
        self.compose_layer_hint(e, scope, false, has_effects, into);
    }

    fn await_media(&self, e: u32, kind: Kind, frame: Frame, clip: Frame, into: &mut Scene) {
        if kind == Kind::Media && self.prepares_entering_media() && touches_margin(frame, clip, CULL_MARGIN) {
            let step = Step::Control { kind, frame };
            into.entering_media.push(Command { element: e, instance: self.instance_of(e), step });
        }
    }

    fn move_inside(&mut self, e: u32, scope: &Scope, depth: usize, into: &mut Scene) {
        if depth >= MAX_DEPTH || empty(scope.clip) {
            return;
        }
        let chosen = match self.layout.tree.n(e).kind {
            Kind::Fits => Some(self.layout.tree.chosen(e)),
            kind if kind.transparent() => scope.chosen(),
            _ => None,
        };
        let pinned = scope.pinned();
        for at in 0..self.layout.tree.children(e).len() {
            let child = self.layout.tree.children(e)[at];
            if self.layout.tree.style(child).has(flag::HIDDEN) || self.paints[child as usize].masks
                || (!pinned.is_empty() && pinned.contains(&child)) || chosen.is_some_and(|id| !self.holds(child, id))
            {
                continue;
            }
            let node = self.layout.tree.n(child);
            let (kind, own) = (node.kind, node.frame);
            let mut rare = scope.rare_or_empty();
            rare.chosen = chosen;
            let mut inner_clip = scope.clip;
            let mut inner_origin = scope.origin;
            if !kind.transparent() {
                let layer = self.layer(child, own);
                let shown = self.moved(child, kind, layer, scope, &mut into.wake);
                let entry = self.entrances.pose(child);
                let opacity = shown.map_or(self.paints[child as usize].opacity, |s| s.opacity)
                    * entry.map_or(1., |pose| pose.opacity);
                if opacity <= UNSEEN && !(entry.is_some() && self.matching.matches_views) {
                    continue;
                }
                let effects = self.effects.get(&child).map(Arc::as_ref);
                if kind == Kind::Scene3D && !self.movers.lending || effects.is_some_and(|fx| fx.bends_below) {
                    continue;
                }
                let [x, y] = scope.origin;
                let local = shown.map_or(layer, |s| s.frame);
                let frame = Frame { x: x + local.x, y: y + local.y, ..local };
                self.await_media(child, kind, frame, scope.clip, into);
                if self.clips_children_with(child, kind, effects) {
                    let blur = shown.and_then(|s| s.blur).unwrap_or_else(|| effects.map_or(0., |fx| fx.blur));
                    let blur = entry.map_or(blur, |pose| pose.blur(blur, self.limits.blur));
                    if !touches_margin(frame, scope.clip, CULL_MARGIN + 3. * blur) {
                        continue;
                    }
                    inner_clip = self.seen_through(child, scope.clip, frame);
                }
                let offset = self.layout.tree.offset(child);
                let before = self.grown_before_content(child, shown.map(|shown| shown.frame));
                inner_origin = [frame.x + before + own.x - layer.x - offset.x, frame.y + own.y - layer.y - offset.y];
                rare.pinned = &[];
            }
            let inner = Scope { clip: inner_clip, origin: inner_origin, rare: Some(&rare), ..*scope };
            self.move_inside(child, &inner, depth + 1, into);
        }
    }

    fn move_panels(&mut self, e: u32, scope: &Scope<'_>, depth: usize, wake: &mut Option<f64>) {
        if depth >= MAX_DEPTH || self.layout.tree.style(e).has(flag::HIDDEN) {
            return;
        }
        for at in 0..self.layout.tree.children(e).len() {
            let child = self.layout.tree.children(e)[at];
            let node = self.layout.tree.n(child);
            let (kind, own) = (node.kind, node.frame);
            if !kind.transparent() {
                self.moved(child, kind, self.layer(child, own), scope, wake);
            }
            self.move_panels(child, scope, depth + 1, wake);
        }
    }

    #[inline(never)]
    fn move_near(&mut self, e: u32, scope: &Scope<'_>, into: &mut Scene) {
        let clip = scope.reach();
        if !empty(clip) && self.stirs(e) && self.reaches_into(e, widened_clip(clip, CULL_MARGIN), scope.origin) {
            let depth = into.depth;
            self.move_culled(e, scope, depth, into);
        }
    }

    fn move_culled(&mut self, e: u32, scope: &Scope<'_>, depth: usize, into: &mut Scene) {
        if depth >= MAX_DEPTH || self.layout.tree.style(e).has(flag::HIDDEN) {
            return;
        }
        let node = self.layout.tree.n(e);
        let (kind, own, leaf) = (node.kind, node.frame, node.kids.count == 0);
        if kind.transparent() {
            let chosen = scope.chosen();
            for at in 0..self.layout.tree.children(e).len() {
                let child = self.layout.tree.children(e)[at];
                if !self.paints[child as usize].masks
                    && chosen.is_none_or(|chosen| self.holds(child, chosen))
                {
                    self.move_culled(child, scope, depth + 1, into);
                }
            }
            return;
        }
        let layer = self.layer(e, own);
        let mut ignored = None;
        let shown = self.moved(e, kind, layer, scope, &mut ignored);
        self.leave_shader(e);
        let opacity = shown.map_or(self.paints[e as usize].opacity, |s| s.opacity)
            * self.entrances.pose(e).map_or(1.0, |p| p.opacity);
        if opacity <= UNSEEN || self.effects.get(&e).is_some_and(|fx| self.shows_back(e, fx)) {
            return;
        }
        let ring = (leaf && kind == Kind::InfiniteProgress).then(|| self.effects.get(&e).and_then(|fx| fx.ring()).copied()).flatten();
        let near = |rim: Frame| {
            let [x, y] = scope.origin;
            let ring = Frame { x: layer.x + x, y: layer.y + y, ..layer };
            ring.x - CULL_MARGIN <= rim.x + rim.width && ring.x + ring.width + CULL_MARGIN >= rim.x
                && ring.y - CULL_MARGIN <= rim.y + rim.height && ring.y + ring.height + CULL_MARGIN >= rim.y
        };
        if let Some(ring) = ring && scope.rim().is_some_and(near) && !self.layout.tree.is_off_slide(e) {
            ring.tick(
                self.view(e),
                self.movers.time,
                self.movers.lag,
                |t| self.clocked_at(e, t),
                self.pauses_loops(e),
                &mut Pen { element: e, instance: self.instance_of(e), unseen: false, into },
            );
        }
        if leaf || kind == Kind::Scene3D {
            return;
        }
        let [x, y] = scope.origin;
        let around = |f: Frame| Frame { x: f.x + x, y: f.y + y, ..f };
        let arrival = self.matching.arriving_frame(e);
        let before = self.grown_before_content(e, shown.filter(|_| arrival.is_none()).map(|shown| shown.frame));
        let content = arrival.unwrap_or_else(|| around(match shown {
            Some(Shown { frame, .. }) => Frame {
                x: own.x + frame.x - layer.x,
                y: own.y + frame.y - layer.y,
                width: own.width + frame.width - layer.width,
                height: own.height + frame.height - layer.height,
            },
            None => own,
        }));
        let frame = arrival.map_or_else(
            || around(shown.map_or(layer, |shown| shown.frame)),
            |f| Frame {
                x: f.x + (layer.x - own.x),
                y: f.y + (layer.y - own.y),
                width: (f.width + (layer.width - own.width)).max(0.),
                height: (f.height + (layer.height - own.height)).max(0.),
            },
        );
        let clips = self.clips_children(e, kind);
        if clips && !touches_margin(frame, scope.clip, CULL_MARGIN) {
            return;
        }
        let scrolls = matches!(kind, Kind::Scroll | Kind::HScroll);
        let offset = if scrolls { self.layout.tree.offset(e) } else { Default::default() };
        let outer = self.scrolled();
        let slide = if scrolls { self.enter(e, scope.stage(), &mut ignored) } else { [0.0; 2] };
        let inner_chosen = match kind {
            Kind::Fits => Some(self.layout.tree.chosen(e)),
            _ => None,
        };
        let rare = ScopeRare { chosen: inner_chosen, cube: None, ..scope.rare_or_empty() };
        let inner = Scope {
            clip: if clips { Frame::default() } else { scope.clip },
            origin: [content.x + before - offset.x - slide[0], content.y - offset.y - slide[1]],
            rare: Some(&rare),
            ..*scope
        };
        let wide = (!empty(inner.clip)).then(|| widened_clip(inner.clip, CULL_MARGIN));
        for at in 0..self.layout.tree.children(e).len() {
            let child = self.layout.tree.children(e)[at];
            if !self.paints[child as usize].masks
                && inner_chosen.is_none_or(|chosen| self.holds(child, chosen))
                && wide.is_none_or(|clip| self.reaches_into(child, clip, inner.origin))
            {
                self.move_culled(child, &inner, depth + 1, into);
            }
        }
        if scrolls {
            self.leave(outer);
        }
    }

    fn compose_layer(&mut self, e: u32, scope: &Scope<'_>, is_alone: bool, into: &mut Scene) {
        let has_effects = !self.effects.is_empty() && self.effects.get(&e).is_some();
        self.compose_layer_hint(e, scope, is_alone, has_effects, into);
    }

    fn clip_wait(&self, e: u32, start: usize, scope: &Scope<'_>, into: &Scene) -> Option<f64> {
        let Some(Command { element, step: Step::Group { effect: Effect::Clip(shell), end }, .. }) = into.commands.get(start) else { return None };
        if *element != e || *end as usize != into.commands.len() || shell.radii != [0.; 4] || scope.shift().is_some()
            || self.movers.lag != 0. || self.movers.tail != 0. || self.movers.clocks.above(&self.layout.tree, e)
            || self.effects.get(&e).is_some_and(|fx| fx.anchor.is_some())
        {
            return None;
        }
        let motion = self.movers.motions.get(&e).filter(|motion| !motion.has_running_tracks())?;
        let (speed, left) = motion.playing()?.steady_width(scope.stage()?.time)?;
        let pixels = scope.grid().density().max(1.);
        let slack = self.scroll_slack(e, scope.grid())[0];
        let edge = pixels * if self.layout.tree.n(e).has(bit::RTL) { -shell.frame.x - slack } else { shell.frame.x + shell.frame.width + slack };
        let way = if speed > 0. {
            (edge - 1.5 * PIXEL_TOLERANCE).ceil() + 2. * PIXEL_TOLERANCE - edge
        } else {
            edge - (edge - 0.5 * PIXEL_TOLERANCE).ceil() + 1.
        };
        Some((way / (speed.abs() * pixels)).min(left).max(FRAME))
    }

    fn compose_layer_hint(&mut self, e: u32, scope: &Scope<'_>, is_alone: bool, has_effects: bool, into: &mut Scene) {
        let node = self.layout.tree.n(e);
        let (kind, own, leaf) = (node.kind, node.frame, node.kids.count == 0);
        let transparent = kind.transparent();
        if has_effects && matches!(kind, Kind::Media | Kind::VStack | Kind::ZStack | Kind::HStack)
            && !is_alone && !self.native_loops
            && matches!(self, Self::Layout(_)) && scope.pass.includes.is_none()
            && self.effects.get(&e).and_then(|fx| fx.motions.as_ref()).is_some_and(|motion| {
                motion.scrub.is_none() && (self.movers.has_motion(e) || motion.keyframes.as_ref().is_some_and(|keys| keys.carries()))
            })
        {
            let mut wake = None;
            let frame = if self.paints[e as usize].insets { self.layer(e, own) } else { own };
            let shown = self.moved(e, kind, frame, scope, &mut wake);
            let (start, first) = (into.commands.len(), into.playing.len());
            self.compose_layer_slow(e, scope, false, true, PreMoved::Known(shown), into);
            if let Some(wait) = wake {
                if self.carry_leaves(e, shown, scope, (start, first), into).is_some() {
                    into.turns_at = Some(into.turns_at.map_or(wait, |at| at.min(wait)));
                    return;
                }
                if wait == FRAME && self.movers.lag == 0. && self.movers.tail == 0.
                    && let Some(stage) = scope.stage()
                    && !self.movers.clocks.above(&self.layout.tree, e)
                    && let Some(Command { element, step: Step::Group { effect: Effect::Opacity(alpha), end }, .. }) = into.commands.get(start)
                    && *element == e && *end as usize == into.commands.len()
                    && into.commands[start + 1..].iter().any(|cmd| matches!(cmd.step, Step::Control { kind: Kind::Media, .. }))
                    && let Some(key) = self.movers.motions.get(&e).and_then(|motion| motion.fade_turn())
                    && key.sample(stage.time) == Some(*alpha as f32)
                {
                    into.cleanup = Some(into.cleanup.map_or(key.end, |end| end.min(key.end)));
                    into.fade_turns.push((start, key));
                    into.turns_at = Some(into.turns_at.map_or(wait, |at| at.min(wait)));
                    into.breaks += 1;
                    return;
                }
                let rest = Some(wait).filter(|wait| *wait == FRAME).and_then(|_| self.clip_wait(e, start, scope, into));
                into.is_paced |= rest.is_some();
                let wait = rest.unwrap_or(wait);
                into.wake = Some(into.wake.map_or(wait, |old| old.min(wait)));
            }
            return;
        }
        if leaf && matches!(kind, Kind::Image | Kind::Rect | Kind::Circle | Kind::Spacer) && has_effects && !is_alone && !self.native_loops && !self.paints[e as usize].insets
            && self.effects.get(&e).and_then(|fx| fx.motions.as_ref()).is_some_and(|motion| {
                motion.scrub.is_none() && motion.keyframes.as_ref().is_some_and(|keys| keys.plays_in_window(kind) || keys.plays_apart(kind))
            })
        {
            let mut wake = None;
            let shown = self.moved(e, kind, own, scope, &mut wake);
            let start = into.commands.len();
            self.compose_layer_slow(e, scope, false, true, PreMoved::Known(shown), into);
            if let Some(wait) = wake {
                if let Some(shown) = shown && (kind != Kind::Image || shown.turn.scale == [1.; 2])
                    && let Some(stage) = scope.stage()
                    && let Some(Command { step: Step::Group { effect: Effect::Transform(pose), .. }, .. }) = into.commands.get(start)
                    && let Some(opacity) = into.faded_leaf(start + 1..into.commands.len())
                    && self.movers.lag == 0. && self.movers.tail == 0. && !self.movers.clocks.above(&self.layout.tree, e)
                    && let Some(motion) = self.movers.motions.get(&e).filter(|m| !m.has_running_tracks())
                    && let Some(track) = motion.playing().filter(|t| !t.is_paused() && t.source.plays_in_window(kind))
                {
                    let [x, y] = into.turn_origin(start);
                    let pivot = self.pivot(e, Frame { x, y, ..shown.frame });
                    let key = PictureTurn { composed: stage.time, track: track.clone(), turn: shown.turn, pivot, clock: 0. };
                    if key.sample(stage.time) == Some(*pose) && key.opacity(stage.time) == opacity {
                        into.picture_turns.push((start, key));
                        into.turns_at = Some(into.turns_at.map_or(wait, |at| at.min(wait)));
                        into.breaks += 1;
                        return;
                    }
                }
                if let Some(leaf) = shown.and_then(|shown| self.leaf_loop(e, shown, scope, into))
                    && leaf.shows(&into.commands[start..], &into.paths)
                {
                    into.playing.push((start, into.commands.len(), Playing::Leaf(Arc::new(leaf))));
                    into.turns_at = Some(into.turns_at.map_or(wait, |at| at.min(wait)));
                    into.breaks += 1;
                    return;
                }
                into.wake = Some(into.wake.map_or(wait, |old| old.min(wait)));
            }
            return;
        }
        let mut pre_moved = PreMoved::Unchecked;
        if !is_alone
            && scope.rare.is_none()
            && matches!(self, Self::Layout(_))
            && {
                let paint = &self.paints[e as usize];
                !paint.insets && paint.opacity > UNSEEN && !(into.native_loops && paint.groups_transform)
            }
            && (transparent || matches!(kind, Kind::HStack | Kind::VStack | Kind::ZStack | Kind::Spacer | Kind::Rect | Kind::Circle)
                || leaf && matches!(kind, Kind::Text | Kind::Image))
            && !self.effects.has_scroll_paths()
            && !self.is_fractional(e)
            && (!scope.answers().includes(e) || self.answers.look(e).is_none())
            && (!scope.signs() || self.signs.look(e).is_none())
            && !self.signs.light(e)
            && !self.signs.has_lights()
            && !self.tabs.shows(e) && self.tabs.element() != Some(e)
            && (!scope.transforms()
                || (self.poses.is_empty() || !self.poses.contains_key(&e))
                && (self.watched.is_empty() || !self.watched.contains_key(&e))
                && self.entrances.interval(e).is_none()
                && self.entrances.pose(e).is_none()
                && self.matching.arriving_frame(e).is_none()
                && self.matching.transform(e).is_none()
                && (self.row_flights.is_empty() || self.row_flight(e).is_none()))
            && !self.matching.named(e)
            && !into.exits.dresses(e)
            && (leaf || transparent || !self.groups_moving_row(e))
            && (leaf || self.lists_children(e) && (transparent || !self.groups_depth(e)))
        {
            let effects = if has_effects {
                match self.effects.get(&e) {
                    Some(fx) if fx.is_hint_static() => Some(Arc::as_ref(fx)),
                    _ => {
                        self.compose_layer_slow(e, scope, is_alone, has_effects, pre_moved, into);
                        return;
                    }
                }
            } else {
                None
            };
            let has_motions = effects.is_some_and(|fx| fx.motions.is_some());
            let effects = if !transparent && (has_motions || self.movers.follows(e)) {
                let found = self.moved(e, kind, own, scope, &mut into.wake);
                if found.is_some() {
                    self.compose_layer_slow(e, scope, is_alone, has_effects, PreMoved::Known(found), into);
                    return;
                }
                if has_effects { self.effects.get(&e).map(Arc::as_ref) } else { None }
            } else {
                effects
            };
            into.listed += usize::from(!leaf && !transparent);
            let paint = &self.paints[e as usize];
            let grid = scope.grid();
            let clip = scope.clip;
            let frame = Frame { x: own.x + scope.origin[0], y: own.y + scope.origin[1], ..own };
            let next = if paint.clips { self.seen_through(e, clip, frame) } else { clip };
            if leaf || !empty(next) || scope.stage().is_none() || !touches_margin(frame, clip, CULL_MARGIN) {
                let spread = if has_effects { 60.0 } else { 0.0 };
                let wide = widened_clip(frame, spread);
                let reached = if spread > 0.0 { touches_margin(frame, clip, spread) } else { overlaps(frame, clip) };
                let seen = !transparent && !empty(wide)
                    && (reached || scope.presenting() && self.layout.tree.ink_in_range(e, frame, clip));
                let shows_blank = self.shows_blank(e, kind, frame, clip);
                let outside_ink = if spread == 0.0 { !reached } else { !overlaps(frame, clip) };
                let unseen = outside_ink && !shows_blank
                    && !(scope.presenting() && self.layout.tree.ink_in_range(e, frame, clip))
                    && !has_motions;
                let above = into.open.len();
                let mut pen = Pen { element: e, instance: self.instance_of(e), unseen, into };
                if !transparent && paint.opacity != 1.0 {
                    pen.open(Effect::Opacity(paint.opacity));
                }
                let mut shell = None;
                if seen {
                    if self.active_field(pen.instance).is_some() && overlaps(frame, scope.visible_clip()) {
                        pen.into.focused_field_seen = true;
                    }
                    if let Some(shades) = effects.and_then(|fx| fx.gradient.as_ref()) {
                        let s = *shell.get_or_insert_with(|| Shell::new(kind, frame, self.shell_radii(e, kind, paint, effects, None, frame)));
                        let gradient = pen.into.gradients.len() as u32;
                        let found = self.gradient(e, shades, s.frame, &mut pen.into.stops);
                        pen.into.gradients.push(found);
                        pen.put(Step::Shade { shell: s, gradient });
                    } else if let Some(color) = self.fill_ink(kind, paint).1.filter(|color| color[3] > 0.0) {
                        let s = *shell.get_or_insert_with(|| Shell::new(kind, frame, self.shell_radii(e, kind, paint, effects, None, frame)));
                        pen.put(Step::Fill { shell: s, color });
                    }
                    if self.native_loops
                        && has_motions
                        && let Some(keys) = effects.and_then(|fx| fx.motions.as_ref()?.keyframes.as_ref())
                        && (keys.shades() || keys.reveals())
                    {
                        pen.into.missing.push((e, key::KEYFRAMES));
                    }
                }
                let body = pen.into.open.len();
                let ink = paint.foreground.or(scope.ink);
                let shows = seen && !is_plain(kind) && !empty(frame) || shows_blank;
                if shows && clips_itself(kind) {
                    self.put_content(e, kind, paint, effects, frame, ink, grid, clip, scope, &mut pen);
                }
                if paint.clips && !(leaf && is_plain(kind)) {
                    let s = *shell.get_or_insert_with(|| Shell::new(kind, frame, self.shell_radii(e, kind, paint, effects, None, frame)));
                    pen.open(Effect::Clip(s));
                }
                if shows && !clips_itself(kind) {
                    self.put_content(e, kind, paint, effects, frame, ink, grid, clip, scope, &mut pen);
                }
                let has_sides = effects.is_some_and(|fx| fx.sides().is_some());
                let edge_shell = if seen && (has_sides || paint.border > 0.0) {
                    Some(*shell.get_or_insert_with(|| Shell::new(kind, frame, self.shell_radii(e, kind, paint, effects, None, frame))))
                } else {
                    None
                };
                if has_effects && (!seen || pen.unseen) {
                    self.leave_shader(e);
                }
                if !leaf && !empty(next) {
                    pen.into.depth += 1;
                    let inner = Scope {
                        pass: scope.pass,
                        rare: None,
                        clip: next,
                        origin: if transparent { scope.origin } else { [frame.x, frame.y] },
                        ink,
                    };
                    self.show_children(e, kind, &inner, pen.into);
                    pen.into.depth -= 1;
                }
                if let Some(s) = edge_shell {
                    pen.close(body);
                    let paint = &self.paints[e as usize];
                    if has_sides || self.movers.has_motion(e) {
                        let effects = if has_effects { self.effects.get(&e).map(Arc::as_ref) } else { None };
                        self.edge(e, kind, paint, effects, s, None, grid, &mut pen);
                    } else {
                        let stroke = Stroke {
                            width: paint.border,
                            color: self.color(paint.border_ink, Named::Separator),
                            dash: TableRange::default(),
                            phase: 0.0,
                            trim: None,
                            cap: Cap::default(),
                            join: Join::default(),
                        };
                        pen.put(Step::Border { shell: s, stroke });
                    }
                }
                pen.close(above);
                return;
            }
            pre_moved = PreMoved::Known(None);
        }
        self.compose_layer_slow(e, scope, is_alone, has_effects, pre_moved, into);
    }

    #[inline(never)]
    fn leaf_loop(&self, e: u32, shown: Shown, scope: &Scope<'_>, into: &Scene) -> Option<super::LeafLoop> {
        let node = self.layout.tree.n(e);
        let step = into.commands.last()?.step;
        let now = scope.stage().filter(|_| self.movers.lag == 0. && self.movers.tail == 0.)?.time;
        let motion = self.movers.motions.get(&e).filter(|m| !m.has_running_tracks() && !self.movers.clocks.above(&self.layout.tree, e))?;
        let track = motion.playing().filter(|t| !t.is_paused() && t.source.plays_apart(node.kind))?;
        let anchor = self.effects.get(&e).and_then(|effects| effects.anchor);
        let shade = match step {
            Step::Shade { gradient, .. } => {
                if !track.source.keeps_size() { return None; }
                let SceneGradient { shape, stops } = into.gradients.get(gradient as usize)?;
                Some((*shape, stops.slice(&into.stops)?.into()))
            }
            _ => None,
        };
        Some(super::LeafLoop {
            track: track.clone(),
            kind: node.kind,
            rest: node.frame,
            origin: scope.origin,
            kept: kept_edge(anchor, node.has(bit::RTL)),
            is_mirrored: node.has(bit::MIRRORED),
            shown,
            now,
            step,
            shade,
            carrier: None,
        })
    }

    fn views_in(&self, e: u32) -> usize {
        self.layout.tree.children(e).iter().map(|&child| if self.layout.tree.n(child).kind.transparent() { self.views_in(child) } else { 1 }).sum()
    }

    fn carry_leaves(&self, e: u32, shown: Option<Shown>, scope: &Scope<'_>, (start, first): (usize, usize), into: &mut Scene) -> Option<()> {
        let node = self.layout.tree.n(e);
        let now = scope.stage().filter(|_| self.movers.lag == 0. && self.movers.tail == 0.)?.time;
        let motion = self.movers.motions.get(&e).filter(|m| !m.has_running_tracks() && !self.movers.clocks.above(&self.layout.tree, e))?;
        let track = motion.playing().filter(|t| !t.is_paused() && t.source.carries())?.clone();
        let (pose, mut at) = match into.commands.get(start)?.step {
            Step::Group { effect: Effect::Transform(pose), end } if end as usize == into.commands.len() => (pose, start + 1),
            _ => (Affine::moved(0., 0.), start),
        };
        let mut carrier = super::leaf::Carrier { track, rest: shown?.turn.offset, is_mirrored: node.has(bit::MIRRORED) };
        carrier.rest = carrier.place(carrier.track.progress(now)?);
        let is_alone = [pose.a, pose.b, pose.c, pose.d] == [1., 0., 0., 1.]
            && (pose.tx - carrier.rest[0]).abs() < 1e-6 && (pose.ty - carrier.rest[1]).abs() < 1e-6
            && into.playing.len() - first == self.views_in(e)
            && into.playing[first..].iter().all(|(from, end, playing)| {
                std::mem::replace(&mut at, *end) == *from && matches!(playing, Playing::Leaf(leaf) if leaf.carrier.is_none())
            });
        if !is_alone || at != into.commands.len() { return None; }
        for (.., playing) in &mut into.playing[first..] {
            if let Playing::Leaf(leaf) = playing { Arc::make_mut(leaf).carrier = Some(carrier.clone()); }
        }
        Some(())
    }

    fn compose_layer_slow(&mut self, e: u32, scope: &Scope<'_>, is_alone: bool, has_effects: bool, pre_moved: PreMoved, into: &mut Scene) {
        if scope.pass.includes.is_some_and(|includes| !includes(self.instance_of(e))) { return; }
        let grid = scope.grid();
        let node = self.layout.tree.n(e);
        let (kind, own, leaf) = (node.kind, node.frame, node.kids.count == 0);
        let mut clip = scope.clip;
        let mut unshadowed = scope.unshadowed().copied();
        let transparent = kind.transparent();
        let mut paint = self.paints[e as usize];
        let mut owned_effects: Option<Arc<Effects>> = None;
        let layer = if paint.insets { self.layer(e, own) } else { own };
        let mut shown = match pre_moved {
            PreMoved::Known(shown) => shown,
            PreMoved::Unchecked => {
                if transparent || matches!(self, Self::Layout(_)) && !has_effects && !self.movers.follows(e) {
                    None
                } else {
                    self.moved(e, kind, layer, scope, &mut into.wake)
                }
            }
        };
        if let Some(shown) = shown.as_mut().filter(|_| is_alone) {
            (shown.frame, shown.opacity, shown.turn) = (layer, 1., Turn::STILL);
        }
        if let Some(shown) = &shown {
            (paint.opacity, paint.border) = (shown.opacity, shown.border);
            if has_effects
                && let Some(base) = self.effects.get(&e)
                && (shown.blur.is_some() || shown.shadow.is_some() || base.shadow.is_some()
                    || shown.trim.is_some() || shown.phase.is_some()
                    || base.shader().is_some() && self.movers.glides_shader(e))
            {
                let base = Arc::clone(base);
                let motion = match self {
                    Self::Layout(page) => page.movers.motions.get_mut(&e),
                    Self::Displayed(_) => None,
                };
                owned_effects = Some(motion.map_or_else(|| base.following(shown), |motion| motion.follow(&base, shown)));
            }
        }
        if is_alone {
            paint.opacity = 1.;
            if has_effects && let Some(base) = self.effects.get(&e) {
                Arc::make_mut(owned_effects.get_or_insert_with(|| Arc::clone(base))).stand_alone();
            }
        }
        let path = if transparent || is_alone { None } else { self.path_shift(e) };
        if let Some(opacity) = path.and_then(|path| path.opacity) {
            paint.opacity = opacity;
        }
        let mut side = None;
        if let Some(container) = scope.cube()
            && !transparent
            && let Some(index) = self.cube_side(container, e)
        {
            let frame = shown.map_or(layer, |shown| shown.frame);
            side = Some(self.cube_face(container, index, e, frame));
            if let Some(Some(face)) = side {
                paint.opacity = face.opacity;
            }
        }
        let feedback = !transparent && !is_alone;
        let sign = if feedback && scope.signs() { self.signs.look(e) } else { None };
        let answer = if feedback && scope.answers().includes(e) { self.answers.look(e) } else { None };
        if let Some(sign) = sign {
            paint.opacity = sign.opacity.unwrap_or(paint.opacity);
            into.wake = Some(into.wake.map_or(sign.wake, |old| old.min(sign.wake)));
        }
        if let Some(answer) = answer {
            paint.opacity *= answer.dim;
            into.wake = answer.wake.map(|wake| into.wake.map_or(wake, |old| old.min(wake))).or(into.wake);
        }
        let looped = if shown.is_some() && !is_alone { self.movers.looped(e).cloned() } else { None };
        let loops = |part| looped.as_ref().is_some_and(|known| known.has(part));
        let native = shown.as_ref().filter(|_| !is_alone).and_then(|_| self.movers.playback(e));
        let resize = native.and_then(|p| p.resize);
        let slide = native.and_then(|p| p.slide.clone());
        let native_turn = native.and_then(|p| p.turn.clone());
        let native_fade = native.and_then(|p| p.fade.clone());
        let native_fill = native.and_then(|p| p.fill.clone());
        let native_shadow = native.and_then(|p| p.shadow.clone());
        let (turns, fades) = (loops(LoopPart::Turn) || native_turn.is_some(), loops(LoopPart::Fade) || native_fade.is_some());
        let keeps_opacity = paint.opacity <= UNSEEN && self.keeps_opacity_layer(e, kind);
        let unseen = paint.opacity <= UNSEEN && !fades && !keeps_opacity || side == Some(None);
        let transforms = scope.transforms() && !is_alone;
        let holding_exit = scope.holding_exit();
        let plays_entry = transforms && !holding_exit && self.entrances.interval(e).is_some();
        let entrance = if transforms && !holding_exit && !plays_entry { self.entrances.pose(e) } else { None };
        let keep_exit = !unseen && scope.stage().is_some()
            && (!self.matching.matches_views || self.entrances.timer_pending)
            && entrance.is_some_and(|p| p.opacity == 0.)
            && self.keeps_entrance(e) && self.can_hold_exit(e, 0);
        let entrance = entrance.filter(|_| !keep_exit);
        if let Some(p) = entrance {
            paint.opacity *= p.opacity;
        }
        let [x, y] = scope.origin;
        let around = |frame: Frame| Frame { x: frame.x + x, y: frame.y + y, ..frame };
        if entrance.is_some() && !plays_entry && overlaps(around(layer), scope.clip) {
            let next = self.entrances.first_fade_delay(e).unwrap_or(FRAME).max(FRAME);
            into.wake = Some(into.wake.map_or(next, |wake| wake.min(next)));
        }
        let arrival = if transforms { self.matching.arriving_frame(e) } else { None };
        let before = self.grown_before_content(e, shown.filter(|_| arrival.is_none()).map(|shown| shown.frame));
        let mut content = arrival.unwrap_or_else(|| around(match shown {
            Some(Shown { frame, .. }) => Frame {
                x: own.x + frame.x - layer.x,
                y: own.y + frame.y - layer.y,
                width: own.width + frame.width - layer.width,
                height: own.height + frame.height - layer.height,
            },
            None => own,
        }));
        let mut frame = arrival.map_or_else(
            || around(shown.map_or(layer, |shown| shown.frame)),
            |f| Frame {
                x: f.x + (layer.x - own.x),
                y: f.y + (layer.y - own.y),
                width: (f.width + (layer.width - own.width)).max(0.),
                height: (f.height + (layer.height - own.height)).max(0.),
            },
        );
        if kind == Kind::InfiniteProgress && shown.is_some() {
            (content.width, content.height) = (layer.width, layer.height);
        }
        if scope.is_shifted() && shown.is_none() && arrival.is_none()
            && let Some(snapped) = self.snapped_frame(e, frame, grid.density().max(1.))
        {
            let (dx, dy) = (snapped.x - frame.x, snapped.y - frame.y);
            let (dw, dh) = (snapped.width - frame.width, snapped.height - frame.height);
            frame = snapped;
            content = Frame {
                x: content.x + dx,
                y: content.y + dy,
                width: (content.width + dw).max(0.),
                height: (content.height + dh).max(0.),
            };
        }
        if let Some(color) = entrance.and_then(|p| self.lifted_backdrop(e, p.opacity)) {
            let shell = Shell { frame: around(own), radii: [0.; 4], smooth: false };
            into.commands.push(Command { element: e, instance: self.instance_of(e), step: Step::Fill { shell, color } });
        }
        if has_effects
            && self.effects.has_cubes()
            && let Self::Layout(page) = self
            && let Some(stage) = scope.stage()
            && let Some(cube) = page.effects.get(&e).and_then(|fx| fx.cube())
            && page.cubes.follow(e, cube, stage.time)
        {
            into.wake = Some(into.wake.map_or(FRAME, |wake| wake.min(FRAME)));
        }
        let mut leaning = None;
        let tilt = if has_effects && !transparent {
            owned_effects.as_deref().or_else(|| self.effects.get(&e).map(Arc::as_ref))
                .and_then(|fx| fx.tilt().cloned())
        } else {
            None
        };
        if let Some(tilt) = tilt {
            let mut light_moves = false;
            let bounds = around(own);
            let aimed = if self.paints[e as usize].is_disabled { Frame::default() } else { bounds };
            if let Self::Layout(page) = self && page.tilts.follow(e, &tilt, scope.stage(), aimed, scope.transform()) {
                into.wake = Some(into.wake.map_or(FRAME, |wake| wake.min(FRAME)));
                light_moves = tilt.argument.is_some();
            }
            if into.shown.is_some() && tilt.tracks_pointer() {
                if let Some(reference) = tilt.reference {
                    if !into.tilt_refs.contains(&reference) {
                        into.tilt_refs.push(reference);
                    }
                } else if let Some(inverse) = scope.transform().inverse() {
                    into.tilt_pointers.push(PointerBox { frame: bounds, inverse });
                }
            }
            let current = owned_effects.as_deref().or_else(|| self.effects.get(&e).map(Arc::as_ref));
            let Some(look) = self.tilt_look(e, current, [layer.width, layer.height], grid.density().max(1.)) else {
                return;
            };
            if !look.is_visible {
                return;
            }
            if let Some((slot, value)) = look.argument {
                let needs_update = owned_effects.as_deref()
                    .or_else(|| self.effects.get(&e).map(Arc::as_ref))
                    .and_then(|fx| fx.shader())
                    .is_some_and(|shader| shader.needs_argument(slot, value));
                if needs_update || light_moves {
                    let target = owned_effects.get_or_insert_with(|| Arc::clone(self.effects.get(&e).unwrap()));
                    if let Some(shader) = Arc::make_mut(target).extra.as_deref_mut().and_then(|ex| ex.shader.as_deref_mut()) {
                        if needs_update {
                            shader.set_argument(slot, value);
                        }
                        // A light that is on its way draws a costly shader coarse, as
                        // a moving one; the frame after it stops draws it sharp.
                        shader.lit_moves = light_moves;
                    }
                }
            }
            leaning = look.matrix;
        }
        let effects = if has_effects {
            owned_effects.as_deref().or_else(|| self.effects.get(&e).map(Arc::as_ref))
        } else {
            None
        };
        let fractional = !transparent && self.is_fractional(e);
        let named_match = !transparent && self.matching.named(e);
        if let Some((world, _)) = scope.physics()
            && let Some(body) = effects.and_then(|fx| fx.body())
            && into.simulations.lock().is_ok_and(|mut sims| sims.skips(world, self.identity(e), body))
        {
            self.leave_shader(e);
            return;
        }
        let impure = matches!(
            kind,
            Kind::Scroll | Kind::HScroll | Kind::Scene3D | Kind::Spinner | Kind::PieChart
                | Kind::Progress | Kind::Slider | Kind::StepSlider | Kind::InfiniteProgress
                | Kind::RadialProgress | Kind::Segments | Kind::ColorPicker
                | Kind::TimePicker | Kind::KeyEntry | Kind::VoiceBlob | Kind::GlassWave
                | Kind::FireTimer | Kind::Particles | Kind::Chart | Kind::ChartPreview
                | Kind::ChartLegend | Kind::CodeField | Kind::TextField | Kind::SearchField
                | Kind::TokenField
        ) || is_alone
            || answer.is_some()
            || sign.is_some()
            || self.signs.light(e)
            || side.is_some()
            || entrance.is_some()
            || keep_exit
            || arrival.is_some()
            || fractional
            || self.tabs.shows(e)
            || self.tabs.element() == Some(e)
            || !self.watched.is_empty() && self.swaps_children(e)
            || named_match
            || transparent && self.matching.named(e)
            || effects.is_some_and(|fx| fx.is_impure() || self.shows_back(e, fx) || fx.toggle().is_some_and(|toggle| self.moves_switch(e, toggle.on, into)));
        into.breaks += usize::from(impure);
        let displacement = effects.is_some_and(|fx| fx.bends_below);
        let leaf = leaf && effects.is_none_or(|fx| fx.physics().is_none()) || displacement && !into.native_loops;
        let is_matchable = entrance.is_some() && self.matching.matches_views;
        let returns = unseen && !is_matchable && scope.stage().is_some() && self.returns_while_leaving(e);
        if returns {
            paint.opacity = entrance.map_or(1., |p| p.opacity);
        }
        let held = !unseen && entrance.is_some() && paint.opacity == 0. && self.nested_entrance(e).is_some() && self.holds_shapes(e, 0);
        if !transparent && (paint.opacity <= UNSEEN && !held && !fades && !keeps_opacity || side == Some(None) || effects.is_some_and(|fx| self.shows_back(e, fx))) {
            let enters = !unseen && entrance.is_some();
            let is_awaited = kind != Kind::Scene3D && self.matching.matches_views && !effects.is_some_and(|fx| self.shows_back(e, fx));
            if enters && is_awaited {
                self.await_media(e, kind, frame, clip, into);
            }
            if !leaf && enters && (self.movers.lending && self.native_loops || is_awaited) {
                let clip = if self.clips_children_with(e, kind, effects) { self.seen_through(e, clip, frame) } else { clip };
                let offset = self.layout.tree.offset(e);
                let origin = [content.x + before - offset.x, content.y - offset.y];
                let rare = ScopeRare { cube: None, pinned: &[], ..scope.rare_or_empty() };
                let inner = Scope { clip, origin, rare: Some(&rare), ..*scope };
                self.move_inside(e, &inner, into.depth + 1, into);
            }
            self.leave_shader(e);
            return;
        }
        let rests = keep_exit && !self.movers.lending
            || !self.native_loops && (keep_exit || returns || held && !self.matching.matches_views);
        let softened = if let Some((world, container)) = scope.physics()
            && let Some(spec) = effects.and_then(|fx| fx.soft())
        {
            let (id, offset) = (self.identity(e), self.turn(e).offset);
            let size = [frame.width, frame.height];
            into.simulations.lock().ok().and_then(|mut s| {
                s.place_soft(world, id, spec, size, container.center(frame), offset)
            })
        } else {
            None
        };
        if softened.as_ref().is_some_and(|soft| soft.outline.is_none()) {
            return;
        }
        let above = into.open.len();
        let mut pen = Pen { element: e, instance: self.instance_of(e), unseen: false, into };
        let hidden_exit = returns || keep_exit;
        if hidden_exit {
            pen.into.exits.unseen.push(pen.into.commands.len());
            pen.open(Effect::Opacity(0.));
        }
        if let Some((start, duration, _)) = resize { pen.finish_at(start + duration); }
        if let Some(slide) = slide {
            clip = all_source();
            pen.play(slide, [0.; 2]);
            pen.open(Effect::Transform(Affine::scaled(1., 1.)));
        }
        if transforms && let Some(travel) = self.matching.playback(e) {
            clip = all_source();
            pen.play(travel, [0.; 2]);
            pen.open(Effect::Transform(Affine::scaled(1., 1.)));
        }
        if plays_entry && let Some(entry) = self.entrances.playback(e, frame.width.hypot(frame.height)) {
            clip = all_source();
            pen.play(entry, self.pivot(e, frame));
            pen.open(Effect::Transform(Affine::scaled(1., 1.)));
        }
        let swap = self.open_swap(e, scope, frame, &mut pen);
        let row_flight = if transforms && !self.row_flights.is_empty() {
            self.row_flight(e)
        } else {
            None
        };
        let settling = row_flight.and_then(|row| row.settling(frame, paint.opacity));
        let above_row = pen.level();
        if let Some(settling) = &settling {
            if let Some(slide) = &settling.slide {
                pen.play(slide.clone(), [0.; 2]);
                pen.open(Effect::Transform(Affine::scaled(1., 1.)));
            }
            if let Some((shell, mut color, opacity, fade)) = settling.surface.clone() {
                let level = pen.level();
                if let Some(fade) = fade {
                    pen.play(fade, [0.; 2]);
                    pen.open(Effect::Opacity(opacity));
                } else {
                    color[3] *= opacity;
                }
                pen.put(Step::Fill { shell, color });
                pen.close(level);
            }
        } else if let Some((shell, mut color)) = row_flight.and_then(|row| row.surface(frame)) {
            color[3] *= paint.opacity;
            pen.put(Step::Fill { shell, color });
        }
        let is_settling = settling.is_some();
        let is_swiped = row_flight.is_some();
        let first = pen.into.commands.len();
        let first_group = pen.into.glass_groups.len();
        let first_glass = pen.into.glass.len();
        let first_turn = pen.into.turn_origins.len();
        let first_band = pen.into.moving_masks.len();
        let mut is_flat = false;
        let turn = shown.map(|shown| shown.turn).filter(|&turn| turns || turn != Turn::STILL);
        let pose = match shown {
            Some(_) => turn.map(|turn| self.turned(e, turn, frame)),
            None if transparent || !transforms => None,
            None => self.turn_of(e, frame),
        };
        if let Some((world, _)) = scope.physics()
            && let Some(art) = effects.and_then(|fx| fx.game_art())
        {
            pen.into.game.add(world, frame, self.turn(e).offset, art, self.identity(e), &mut pen.into.game_pictures, pen.into.turn);
        }
        let pose = if let Some((world, container)) = scope.physics()
            && let Some(body) = effects.and_then(|fx| fx.body()) {
            let turn = self.turn(e);
            let scale = shown.map_or(turn.scale, |shown| shown.turn.scale);
            let base = self.turned(e, Turn { scale, ..Turn::STILL }, frame);
            container.pose(frame, turn, base, |position,angle| {
                let id = self.identity(e);
                let item = physics::Item {
                    body: body.clone(),
                    links: effects.and_then(|fx| fx.links().cloned()),
                    name: self.layout.tree.n(e).name,
                    label: effects.and_then(|fx| fx.body_id().cloned()),
                    circle: kind == Kind::Circle,
                    corner: self.paints[e as usize].radius,
                    size: [frame.width, frame.height],
                    layout: container.center(frame),
                };
                let mut sims = pen.into.simulations.lock().ok()?;
                let pose = sims.place(world, id, item, position, angle)?;
                if self.game_queries.is_some() && let Some(record) = sims.controller(world, id) {
                    pen.into.game.controller(world, self.layout.tree.n(e).name, record);
                }
                Some(pose)
            }).or(pose)
        } else if let Some(soft) = &softened {
            let base = self.turned(e, Turn { scale: self.turn(e).scale, ..Turn::STILL }, frame);
            Some(base.then(Affine::moved(soft.shift[0], soft.shift[1])))
        } else {
            pose
        };
        let face = side.flatten();
        let pose = if face.is_some() { None } else { pose };
        let pose = if is_alone || face.is_some() || self.tabs.element().is_none() { pose } else { self.tab_pose(e, frame, pose) };
        let pose = match entrance {
            Some(p) if p.scale != 1. || p.offset.x != 0. || p.offset.y != 0. => {
                let scale = self.turned(e, Turn { scale: [p.scale; 2], ..Turn::STILL }, frame);
                let shifted = Affine::moved(p.offset.x, p.offset.y);
                Some(pose.map_or(scale, |model| scale.then(model)).then(shifted))
            }
            _ => pose,
        };
        let turned = match shown {
            _ if is_alone => None,
            Some(_) => self.movers.matrix(e, effects),
            None => effects.and_then(|fx| fx.matrix().map(Arc::as_ref)),
        };
        let projection = looped.as_ref().filter(|track| track.has(LoopPart::Matrix));
        let turned = turned.copied().or_else(|| projection.map(|_| Matrix::IDENTITY));
        let row_shift = row_flight.map(|r| Affine::moved(r.offset(), 0.));
        let pose = super::scroll_path::joined(row_shift.filter(|_| turned.is_none()), pose);
        let pose = if is_alone || self.tabs.element().is_none() { pose } else { self.tab_press(e, frame, pose) };
        let pose = path.map_or(pose, |path| path.moved(pose));
        let pose = sign.filter(|sign| sign.shift != 0.).map_or(pose, |sign| {
            let shift = Affine::moved(sign.shift, 0.);
            Some(pose.map_or(shift, |pose| pose.then(shift)))
        });
        let pressed = answer.filter(|answer| answer.scale != 1.).map(|answer| {
            self.turned(e, Turn { scale: [answer.scale; 2], ..Turn::STILL }, frame)
        });
        let pose = super::scroll_path::joined(pressed.filter(|_| turned.is_none()), pose);
        let pose = answer.and_then(|answer| answer.pull).map_or(pose, |[x, y, right, down]| {
            let pulled = self.turned(e, Turn { scale: [x, y], angle: 0., offset: [right, down] }, frame);
            Some(pose.map_or(pulled, |pose| pulled.then(pose)))
        });
        let scaled = path.and_then(|path| path.scaled(frame));
        let mirrored = self.layout.tree.n(e).has(bit::RTL);
        let unit = effects.and_then(|fx| fx.anchor).map_or([0.5; 2], |a| a.unit(mirrored));
        let anchor = [frame.x + unit[0] * frame.width, frame.y + unit[1] * frame.height];
        if face.is_none()
            && turned.is_some_and(|matrix| flat_around(&matrix, anchor).inverse().is_none())
            && self.movers.bends(e, effects)
        {
            if scope.stage().is_none() && !matches!(self, Self::Displayed(_)) {
                return;
            }
            is_flat = true;
        }
        let own_matrix = match &face {
            Some(face) => face.matrix.as_ref(),
            None => turned.as_ref(),
        };
        let flat_tilt = |m: &&loom_motion::transforms::Matrix| own_matrix.is_none() && is_flat_matrix(m);
        let pose = leaning.iter().filter(flat_tilt).fold(pose, |pose, matrix| {
            let flat = flat_around(matrix, anchor);
            Some(pose.map_or(flat, |pose| flat.then(pose)))
        });
        let has_depth = own_matrix.is_some() || leaning.iter().any(|m| !is_flat_matrix(m));
        let pose = super::scroll_path::joined(scaled.filter(|_| !has_depth), pose);
        let is_moved = pose.is_some() || scope.is_shifted() || fractional;
        let needs_shift = !leaf || own_matrix.is_some() || leaning.is_some() || named_match
            || is_moved && effects.is_some_and(|fx| fx.spaced().is_some());
        let separate = is_moved && pose.is_none() && swap.is_none() && arrival.is_none() && !transparent && !self.path_anchors(e, kind);
        let inner = (is_moved && (needs_shift || separate)).then(|| self.shift_within(e, kind, own, frame, pose, scope.shift(), grid.density().max(1.)));
        let mut own_shift = inner.filter(|_| needs_shift);
        let pose = if separate && inner.is_some_and(|shift| shift.t != scope.transform() || !leaf && shift.is_uneven != scope.is_shifted()) {
            Some(Shift::NONE.t)
        } else {
            pose
        };
        let keeps_transform = pen.native_cycle() && (paint.groups_transform || effects.is_some_and(|fx| fx.scroll_path().is_some()));
        if let Some(pose) = pose.or_else(|| keeps_transform.then_some(Shift::NONE.t)) {
            match pose.inverse() {
                Some(back) => {
                    clip = back.bounds(clip);
                    unshadowed = unshadowed.map(|area| back.bounds(area));
                }
                None if scope.stage().is_some() || matches!(self, Self::Displayed(_)) => is_flat = true,
                None => return,
            }
            if let Some(known) = native_turn.as_ref().or_else(|| looped.as_ref().filter(|_| turns)) {
                clip = all_source();
                pen.play(known.clone(), self.pivot(e, frame));
            }
            pen.into.turn_origins.push((pen.into.commands.len(), [frame.x, frame.y]));
            pen.open(Effect::Transform(pose));
        }
        if answer.is_some() && pen.native_cycle() {
            self.answers.play(e, self.pivot(e, frame), frame.width.max(frame.height), &mut pen);
        }
        let own_anchor = if face.is_some() { [frame.x + frame.width / 2., frame.y + frame.height / 2.] } else { anchor };
        let own_matrix = own_matrix.map(|matrix| (matrix, own_anchor));
        for (matrix, anchor) in own_matrix.into_iter().chain(leaning.iter().filter(|m| !flat_tilt(m)).map(|m| (m, anchor))) {
            let index = pen.into.matrices.len() as u32;
            pen.into.matrices.push(*matrix);
            let corners = self.movers.bends(e, effects) || leaning.is_some();
            pen.into.flat_matrices.push(projected_plane(matrix, frame, anchor, corners));
            pen.into.turn_origins.push((pen.into.commands.len(), [frame.x, frame.y]));
            if let Some(track) = projection {
                pen.play(track.clone(), anchor);
            }
            pen.open(Effect::Project { matrix: index, anchor });
            let Shift { t: outer, is_uneven } = own_shift.unwrap_or(*scope.shift().unwrap_or(&Shift::NONE));
            let whole = flat_around(matrix, anchor).then(outer);
            own_shift = Some(Shift { t: whole, is_uneven: is_uneven && is_even_affine(whole) });
            clip = all_source();
        }
        let inner_pose = super::scroll_path::joined(row_shift, pressed).filter(|_| turned.is_some());
        if let Some(scaled) = super::scroll_path::joined(scaled.filter(|_| has_depth), inner_pose) {
            pen.into.turn_origins.push((pen.into.commands.len(), [frame.x, frame.y]));
            pen.open(Effect::Transform(scaled));
            let Shift { t: outer, is_uneven } = own_shift.unwrap_or(*scope.shift().unwrap_or(&Shift::NONE));
            own_shift = Some(Shift { t: scaled.then(outer), is_uneven });
        }
        let shift = own_shift.as_ref().or(scope.shift());
        let moved = shown.map(Shown::corners).or_else(|| {
            arrival.map(|_| self.shell_radii(e, kind, &paint, effects, None, layer))
        });
        let corners = self.shell_radii(e, kind, &paint, effects, moved, frame);
        let shell = Shell::new(kind, frame, corners);
        let effects = if named_match && let Self::Layout(page) = self {
            let slack = page.scroll_slack(e, grid);
            let bounds = shift.unwrap_or(&Shift::NONE).t.bounds(frame);
            page.matching.note(e, Frame { x: bounds.x + slack[0], y: bounds.y + slack[1], ..bounds }, corners);
            if has_effects {
                owned_effects.as_deref().or_else(|| self.effects.get(&e).map(Arc::as_ref))
            } else {
                None
            }
        } else {
            effects
        };
        if let Some(window) = shown.and_then(|shown| shown.window) {
            let animated = looped.as_ref().filter(|track| track.has(LoopPart::Mask));
            if let Some(track) = animated {
                pen.play(track.clone(), [0.; 2]);
            }
            if window.is_inverted {
                let operand = pen.into.masks.len() as u32;
                pen.into.masks.push(MaskOperand::Path {
                    trim: None,
                    data: window.outside(frame, window.smooth.unwrap_or(shell.smooth)).into(),
                    outline: Vec::new(),
                    stroke: 0.,
                    cap: Cap::Butt,
                    join: Join::Miter,
                    even_odd: true,
                });
                pen.open(Effect::Mask { kind: MaskKind::Path, bounds: frame, stencil: u32::MAX, operand });
            } else {
                let mask = window.frame;
                let region = Frame { x: frame.x + mask.x, y: frame.y + mask.y, ..mask };
                let open = window.radius == 0. && region.x <= clip.x && region.y <= clip.y
                    && region.x + region.width >= clip.x + clip.width && region.y + region.height >= clip.y + clip.height;
                if animated.is_some() || !open || !pen.native_cycle() {
                    pen.open(Effect::Clip(Shell { frame: region, radii: [window.radius; 4], smooth: window.smooth.unwrap_or(shell.smooth) && (animated.is_some() || window.radius > 0.) }));
                }
            }
        } else if let Some(reveal) = shown.and_then(|shown| shown.reveal) {
            if let Some(track) = looped.as_ref().filter(|track| track.reveal_timing().is_some()) {
                pen.play(track.clone(), [0.; 2]);
            }
            pen.into.reveals.push((pen.instance, reveal));
            pen.open(Effect::TextReveal { frame, reveal });
        }
        let mut stencil = None;
        let shown_blur = shown.as_ref().and_then(|s| s.blur).filter(|_| !is_alone);
        if !transparent {
            let base = shown_blur.unwrap_or_else(|| effects.map_or(0., |fx| fx.blur));
            let blur = entrance.map_or(base, |p| p.blur(base, self.limits.blur));
            let fade = native_fade.as_ref().or_else(|| looped.as_ref().filter(|_| fades));
            let shadow_track = if is_alone {
                self.movers.shadow_loop(e)
            } else {
                native_shadow.as_ref().or_else(|| looped.as_ref().filter(|track| track.has(LoopPart::Shadow)))
            };
            let dresses = pen.into.exits.dresses(e);
            let groups_row = self.groups_moving_row(e) && !self.layout.tree.children(e).is_empty();
            let opacity = (paint.opacity != 1. || fade.is_some()
                || !is_alone && !hidden_exit && self.movers.shows_exits && self.movers.has_exit_opacity()
                    && effects.and_then(|fx| fx.motions.as_ref()?.scrub).is_none()
                    && self.movers.time.is_some_and(|now| self.movers.keyed_opacity(&self.layout.tree, e, now).is_some()))
                .then_some(paint.opacity);
            if opacity.is_some()
                || blur > 0.0
                || effects.is_some_and(Effects::opens_group)
                || shadow_track.is_some()
                || dresses || groups_row
            {
                stencil = self.open_effects(opacity, effects, shell, blur, fade, shadow_track, &mut pen);
                if (dresses || groups_row) && !pen.has_look() {
                    if groups_row { pen.into.turn_origins.push((pen.into.commands.len(), [frame.x, frame.y])); }
                    pen.into.breaks += 1;
                    pen.open(Effect::Opacity(1.0));
                }
                if let Some(shader) = effects.and_then(|fx| fx.shader()) {
                    let reach = shader.reach([frame.width, frame.height]);
                    let read = crossing(frame, widened_clip(clip, reach));
                    if reach > 0. && !empty(read) {
                        clip = read;
                    }
                }
            }
        }
        if let Some(outline) = softened.and_then(|soft| soft.outline) {
            let operand = pen.into.masks.len() as u32;
            pen.into.masks.push(MaskOperand::Path {
                trim: None,
                data: outline.into(),
                outline: Vec::new(),
                stroke: 0.,
                cap: Cap::Butt,
                join: Join::Miter,
                even_odd: false,
            });
            pen.open(Effect::Mask { kind: MaskKind::Path, bounds: frame, stencil: u32::MAX, operand });
        }
        let ink = paint.foreground.or(scope.ink);
        let spread = effects.map_or_else(|| 3. * shown_blur.unwrap_or(0.), Effects::spread);
        let spread = entrance.map_or(spread, |p| spread.max(3. * p.blur(0., self.limits.blur)));
        let is_masked = || pen.into.open.iter().any(|&group| {
            let command = &pen.into.commands[group as usize];
            matches!(command.step, Step::Group { effect: Effect::Mask { kind: MaskKind::Content, .. }, .. })
                && (kind != Kind::Text || command.element != self.layout.tree.n(e).parent)
        });
        let room = match kind {
            Kind::Text | Kind::TextField | Kind::SearchField | Kind::TokenField if shown.is_some() && !is_masked() => Frame {
                width: frame.width.max(own.width),
                height: frame.height.max(own.height),
                ..frame
            },
            _ => frame,
        };
        let wide = widened_clip(room, spread);
        let inky = if effects.is_some() { widened_clip(room, spread - CULL_MARGIN) } else { wide };
        if let Some(fx) = effects.filter(|fx| fx.guarded) {
            pen.into.guarded |= !fx.only_secret;
            pen.into.shows_secret |= fx.only_secret;
            if pen.into.native_loops {
                pen.open(Effect::Capture(frame));
            }
        }
        let reached = if spread > 0. || shown.is_some() { touches_margin(room, clip, spread) } else { overlaps(room, clip) };
        let seen = !transparent && !empty(wide)
            && (reached || scope.presenting() && self.layout.tree.ink_in_range(e, inky, clip));
        let bare = matches!(kind, Kind::SearchField | Kind::TokenField) && self.layout.tree.style(e).has(flag::BARE_SEARCH);
        let inked = effects.map_or(wide, |fx| widened_clip(room, spread - (fx.spread() - fx.ink_reach())));
        let shows_blank = self.shows_blank(e, kind, frame, clip);
        let outside_ink = ink_outside_clip(inked, clip, spread, reached);
        if let Some((_, moves)) = swap {
            let id = self.identity(e);
            let outside = kind == Kind::Text && !empty(room) && outside_ink && !seen && !shows_blank
                && !effects.is_some_and(Effects::roams) && entrance.is_none() && !keep_exit && !is_swiped
                && (inked.x >= clip.x + clip.width || inked.x + inked.width <= clip.x);
            let stays_outside = pen.into.swaps.stays_outside(id, outside);
            if moves {
                if (pen.native_cycle() || stays_outside) && let Some(end) = pen.into.swaps.cleanup(id) {
                    pen.finish_at(end);
                } else {
                    pen.again(FRAME);
                }
            }
        }
        pen.unseen = outside_ink && !shows_blank && !(scope.presenting() && self.layout.tree.ink_in_range(e, inked, clip))
            && !effects.is_some_and(Effects::roams)
            && !effects.and_then(Effects::voice).is_some_and(|voice| voice.may_overflow(frame))
            && !(scope.transforms() && (self.poses.get(&e).is_some_and(|pose| {
                let clipped_loop = if kind == Kind::RadialProgress {
                    !overlaps(Frame { height: frame.width, ..frame }, clip)
                } else {
                    effects.and_then(Effects::shimmer).is_some()
                };
                !clipped_loop || effects.and_then(Effects::emitter).is_some()
                    || pose.flips || pose.scale != [1.; 3] || pose.rotation != 0.
            }) || entrance.is_some() || keep_exit
                || self.matching.transform(e).is_some() || is_swiped || (is_alone && !self.row_flights.is_empty() && self.row_flight(e).is_some())));
        if seen {
            let hscroll = kind == Kind::HScroll;
            let active_field = self.active_field(pen.instance).is_some();
            if (hscroll || active_field) && !empty(frame) && !empty(crossing(frame, clip)) {
                if hscroll {
                    pen.into.hscrolls.push(e);
                }
                if active_field && (clip != scope.clip || overlaps(frame, scope.visible_clip())) {
                    pen.into.focused_field_seen = true;
                }
            }
            if !bare {
                if let Some(fill) = native_fill {
                    pen.play(fill, [0.; 2]);
                    pen.put(Step::Fill { shell, color: shown.and_then(|s| s.fill.color).unwrap_or([0.; 4]) });
                } else if effects.is_some_and(Effects::has_surface) {
                    let unseen = pen.unseen;
                    pen.unseen |= (is_flat || outside_ink) && effects.and_then(Effects::shader).is_some_and(|shader| !shader.is_effect());
                    self.surface(kind, &paint, effects, shell, shift, moved.map(|r| r.values[0]), shown.map(|shown| shown.fill.color), shown.map(|shown| shown.edge.color), &mut pen);
                    pen.unseen = unseen;
                } else if !(kind == Kind::TokenField && pen.into.native_loops) {
                    let color = shown.map(|shown| shown.fill.color).unwrap_or_else(|| self.fill_ink(kind, &paint).1);
                    if let Some(color) = color.filter(|color| color[3] > 0.0) {
                        pen.put(Step::Fill { shell, color });
                    }
                }
                if answer.is_some() {
                    self.draw_ripples(e, kind, shell, &mut pen);
                }
            }
            if let Some(effects) = effects {
                if let Some(emitter) = effects.emitter().filter(|emitter| self.draws_emitter(kind, emitter)) {
                    let now = scope.stage().map_or(0., |stage| stage.time);
                    let runs = scope.stage().is_some_and(|stage| stage.active) && (!emitter.is_sprite() || overlaps(frame, clip));
                    let view = self.view(e);
                    let mut emission = pen.into.emissions.take(view).unwrap_or_else(|| super::sparks::Emission::new(Arc::clone(emitter), now, runs));
                    emission.advance(emitter, now, runs);
                    let now = emission.now;
                    let flow = &mut emission.flow;
                    let base = self.theme.color(paint.foreground, "white");
                    flow.update(emitter, [frame.width, frame.height], now, base);
                    let blend = emitter.additive.then(|| super::effects::mixing("plusL")).flatten();
                    let is_plain = emitter.is_plain();
                    let arts = pen.into.arts.len() as u32;
                    let emitter_depth = pen.into.open.len();
                    if kind == Kind::Particles && emitter.is_sprite() {
                        pen.open(Effect::Clip(Shell { frame, radii: [0.; 4], smooth: false }));
                    }
                    if leaf && self.clips_children_with(e, kind, Some(effects)) {
                        pen.open(Effect::Clip(shell));
                    }
                    let first = pen.into.commands.len();
                    let wake = flow.emit(base, now, |spark| {
                        if pen.into.commands.len() >= MAX_LAYERS {
                            pen.into.overflow = true;
                            return false;
                        }
                        let [x, y] = [frame.x + spark.spot[0], frame.y + spark.spot[1]];
                        let depth = pen.into.open.len();
                        if let Some(mode) = blend { pen.open(Effect::Mix(mode)); }
                        if is_plain {
                            let size = spark.side * spark.scale;
                            let radius = size / 2.;
                            let dot = Frame { x: frame.x + (spark.spot[0] - radius), y: frame.y + (spark.spot[1] - radius), width: size, height: size };
                            pen.put(Step::Fill { shell: Shell { frame: dot, radii: [radius; 4], smooth: false }, color: spark.color });
                        } else {
                            let art = emitter.art(spark.cell).map(|name| {
                                pen.into.arts[arts as usize..].iter().position(|known| known == name).unwrap_or_else(|| {
                                    pen.into.arts.push(name.clone());
                                    pen.into.arts.len() - 1 - arts as usize
                                }) as u32 + arts
                            });
                            let tint = emitter.is_tinted(spark.cell, base).then_some(spark.color);
                            if art.is_some() && spark.turn != 0. {
                                let turn = Affine::moved(-x, -y).then(Affine::turned(spark.turn)).then(Affine::moved(x, y));
                                pen.open(Effect::Transform(turn));
                            }
                            pen.put(Step::Spark { art, spot: [x, y], scale: spark.scale, side: spark.side, tint, color: spark.color });
                        }
                        pen.close(depth);
                        true
                    });
                    if let Some(wake) = wake && runs && self.movers.loops().is_some() && flow.reaches(frame, clip, base) {
                        let end = pen.into.commands.len();
                        if !pen.unseen && emitter.loops_separately() && (first < end || !self.native_loops && first < MAX_LAYERS) {
                            let art = emitter.art(0).filter(|_| first == end).map(|name| {
                                pen.into.arts.push(name.clone());
                                arts
                            });
                            let particles = super::ParticleLoop::new(flow, now, base, [frame.x, frame.y], wake);
                            pen.plays(first, (art, [frame.x, frame.y]), Playing::Particles(Arc::new(particles)), wake);
                        } else {
                            pen.again(wake);
                        }
                    }
                    pen.close(emitter_depth);
                    pen.into.emissions.put(view, emission);
                }
                let keyframes = effects.motions.as_ref().and_then(|motions| motions.keyframes.as_ref());
                if keyframes.is_some_and(|keys| keys.shades() || keys.reveals()) && self.native_loops {
                    pen.into.missing.push((e, key::KEYFRAMES));
                }
                if effects.missing != 0 && !(displacement && pen.into.native_loops && effects.missing == key::BACKDROP) {
                    pen.into.missing.push((e, effects.missing));
                    if displacement {
                        pen.into.bent_backdrops.push(e);
                    }
                }
                if effects.loses_particles && effects.missing != key::PARTICLES {
                    pen.into.missing.push((e, key::PARTICLES));
                }
            }
        }
        let clips = self.clips_children_with(e, kind, effects);
        let body = pen.into.open.len();
        let linear_slider = effects.and_then(|fx| fx.slider()).is_some_and(super::slider::Slider::is_linear)
            && touches_margin(wide, clip, CULL_MARGIN);
        let shows = seen && (!is_plain(kind) || effects.is_some_and(|fx| fx.game_art().is_some() || fx.sprite().is_some())) && !empty(room)
            || !transparent && linear_slider
            || kind == Kind::InfiniteProgress && empty(frame) && touches_margin(frame, clip, CULL_MARGIN)
                && !pen.into.open.iter().any(|&group| {
                    let command = &pen.into.commands[group as usize];
                    matches!(command.step, Step::Group { effect: Effect::Mask { kind: MaskKind::Content, bounds, .. }, .. }
                        if empty(bounds) && empty(self.layout.tree.n(command.element).frame))
                })
            || shows_blank;
        if shows && clips_itself(kind) {
            self.put_content(e, kind, &paint, effects, content, ink, grid, clip, scope, &mut pen);
        }
        if clips && !(leaf && is_plain(kind)) {
            let content_clip = if leaf && effects.is_some_and(|fx| fx.shadow.is_some()) {
                Shell { radii: [0.; 4], smooth: false, ..shell }
            } else if kind == Kind::Divider && effects.is_some_and(|fx| fx.corners.is_some()) {
                self.divider_edge(e, &paint, effects, frame, shown.as_ref())
            } else {
                shell
            };
            pen.open(Effect::Clip(content_clip));
        }
        if shows && !clips_itself(kind) {
            self.put_content(e, kind, &paint, effects, content, ink, grid, clip, scope, &mut pen);
        }
        if seen && let Some(dust) = effects.and_then(|fx| fx.dust()) {
            let is_open = pen.level() > body;
            if !is_open && (self.paints[e as usize].clips || matches!(kind, Kind::Scroll | Kind::HScroll)) {
                pen.open(Effect::Clip(shell));
            }
            self.put_dust(e, dust.clone(), frame, clip, scope.stage(), &mut pen);
            if !is_open {
                pen.close(body);
            }
        }
        let emits_particles = seen && is_plain(kind) && effects.is_some_and(|fx| fx.loses_particles || fx.missing == key::PARTICLES || fx.emitter().as_ref().is_some_and(|emitter| !emitter.is_plain()));
        let mut next = clip;
        if !leaf && !empty(clip)
            && let Some(shadow) = effects.and_then(|fx| fx.shadow)
            && shadow.follows_content && shadow.opacity > 0. && self.color(shadow.ink, Named::Black)[3] > 0.
        {
            let visible = *unshadowed.get_or_insert(clip);
            next = crossing(shadow_source(clip, shadow.offset, shadow.radius), widened_clip(visible, CULL_MARGIN));
        }
        if clips {
            unshadowed = None;
            next = self.seen_through(e, next, frame);
        }
        if effects.is_some_and(|fx| fx.bends_bottom) {
            next = seen_in_bend(next, frame);
            pen.into.bends = true;
        }
        if has_effects && (!seen || pen.unseen) {
            self.leave_shader(e);
        }
        let mut mask_scope = None;
        let mut mask_rare = None;
        if kind != Kind::Scene3D && !leaf && empty(next)
            && scope.stage().is_some() && touches_margin(frame, clip, CULL_MARGIN) && self.stirs(e)
        {
            pen.into.breaks += 1;
            let scrolls = matches!(kind, Kind::Scroll | Kind::HScroll);
            let offset = if scrolls { self.layout.tree.offset(e) } else { Default::default() };
            let outer = self.scrolled();
            let slide = if scrolls { self.enter(e, scope.stage(), &mut pen.into.wake) } else { [0.0; 2] };
            let inner_chosen = match kind {
                Kind::Fits => Some(self.layout.tree.chosen(e)),
                _ if transparent => scope.chosen(),
                _ => None,
            };
            let rare = ScopeRare {
                chosen: inner_chosen,
                cube: if transparent { scope.cube() } else { None },
                rim: empty(frame).then_some(frame),
                ..scope.rare_or_empty()
            };
            let inner = Scope {
                clip: Frame::default(),
                origin: if transparent { scope.origin } else { [content.x + before - offset.x - slide[0], content.y - offset.y - slide[1]] },
                rare: Some(&rare),
                ..*scope
            };
            for at in 0..self.layout.tree.children(e).len() {
                let child = self.layout.tree.children(e)[at];
                if !self.paints[child as usize].masks
                    && inner_chosen.is_none_or(|chosen| self.holds(child, chosen))
                {
                    let depth = pen.into.depth + 1;
                    self.move_culled(child, &inner, depth, pen.into);
                }
            }
            if scrolls {
                self.leave(outer);
            }
        }
        if kind == Kind::Scene3D && shows {
            pen.into.has_scene3d = true;
            if scope.stage().is_some() && !self.effects.is_empty() {
                self.move_panels(e, scope, pen.into.depth + 1, &mut pen.into.wake);
            }
        }
        if kind != Kind::Scene3D && !leaf && !empty(next) {
            if !clips && matches!(kind, Kind::Scroll | Kind::HScroll) {
                pen.open(Effect::Viewport(shell));
            }
            let effects = if has_effects {
                owned_effects.as_deref().or_else(|| self.effects.get(&e).map(Arc::as_ref))
            } else {
                None
            };
            if self.tabs.element() == Some(e) {
                self.mark_inside(e, [content.x + before, content.y], pen.into);
            }
            let copies = effects.and_then(|e| e.replicas()).filter(|r| r.count > 1);
            let delayed = copies.filter(|r| r.delay != 0. && scope.stage().is_some());
            if let Some(copies) = copies.filter(|_| delayed.is_none()) {
                pen.open(Effect::Replicate { copies, frame });
                next = all_source();
            } else if delayed.is_some() {
                next = all_source();
            }
            if displacement {
                pen.open(Effect::Composite(frame));
            } else if !transparent && self.effects.has_cuts() && self.holds_cut(e, 0) {
                pen.open(Effect::Composite(crossing(frame, clip)));
            }
            let physics_cfg = effects.and_then(|fx| fx.physics()).cloned();
            let glass_group = effects.and_then(|fx| fx.glass_group());
            let turns_cube = effects.is_some_and(|fx| fx.cube().is_some());
            let has_physics = physics_cfg.is_some();
            let camera = effects.and_then(|fx| fx.camera()).and_then(|camera| camera.transform(self, e, content, grid));
            let scrolls = matches!(kind, Kind::Scroll | Kind::HScroll);
            let offset = if scrolls { self.layout.tree.offset(e) } else { Default::default() };
            let outer = self.scrolled();
            let slide = if scrolls { self.enter(e, scope.stage(), &mut pen.into.wake) } else { [0.0; 2] };
            let inner_pinned = if transparent { scope.pinned() } else { &[] };
            let inner_unshadowed = unshadowed.as_ref();
            let inner_chosen = match kind {
                Kind::Fits => Some(self.layout.tree.chosen(e)),
                _ if transparent => scope.chosen(),
                _ => None,
            };
            let inner_cube = if transparent { scope.cube() } else { turns_cube.then_some(e) };
            let inner_physics = physics_cfg.as_ref().map(|cfg| {
                let id = self.identity(e);
                if let Some(stage) = scope.stage() {
                    pen.into.game.begin(id, content);
                    if let Ok(mut sims) = pen.into.simulations.lock() {
                        sims.heard = self.physics_heard;
                        sims.begin(id, content, cfg.focused(self.physics_focused), self.physics_trust, stage.time);
                        if let Some(t) = camera {
                            sims.set_camera(id, [t.tx + (t.a - 1.) * content.x, t.ty + (t.d - 1.) * content.y, t.a]);
                        }
                        sims.follow_scroll(id, &self.layout.tree, self.layout.tree.n(e).parent);
                        sims.name_container(id, self.layout.tree.n(e).name);
                    }
                }
                (id, body::Container::new(content, cfg.scale))
            }).or_else(|| scope.physics());
            let inner_holding_exit = scope.holding_exit() || keep_exit && self.entrances.timer_pending;
            let has_rare = !inner_pinned.is_empty()
                || inner_unshadowed.is_some()
                || inner_physics.is_some()
                || inner_chosen.is_some()
                || inner_cube.is_some()
                || shift.is_some()
                || inner_holding_exit;
            let inner_rare = has_rare.then(|| ScopeRare {
                pinned: inner_pinned,
                unshadowed: inner_unshadowed,
                physics: inner_physics,
                chosen: inner_chosen,
                cube: inner_cube,
                shift,
                holding_exit: inner_holding_exit,
                rim: None,
            });
            let pass;
            let inner = Scope {
                pass: if kind == Kind::Scroll && clips {
                    let visible = if clip == scope.clip { scope.visible_clip() } else { clip };
                    pass = Pass { viewport: Some(crossing(visible, frame)), ..*scope.pass };
                    &pass
                } else {
                    scope.pass
                },
                rare: inner_rare.as_ref(),
                clip: next,
                origin: if transparent { scope.origin } else { [content.x + before - offset.x - slide[0], content.y - offset.y - slide[1]] },
                ink,
            };
            pen.into.depth += 1;
            let group = glass_group.map(|spacing| {
                let index = pen.into.glass_groups.len();
                let start = pen.into.commands.len() as u32;
                pen.into.glass_groups.push((TableRange { start, count: 0 }, shown.and_then(|shown| shown.spacing).unwrap_or(spacing)));
                pen.into.glass_group_hosts.push((pen.instance, frame));
                index
            });
            let above = pen.level();
            if self.groups_depth(e) && !displacement {
                pen.open(Effect::Composite(frame));
            }
            let mut filmed = None;
            let turned;
            let filmed_rare;
            if let Some(t) = camera
                && let Some(inverse) = t.inverse()
            {
                let Shift { t: outer, is_uneven } = *shift.unwrap_or(&Shift::NONE);
                let whole = t.then(outer);
                turned = Shift { t: whole, is_uneven: is_uneven && is_even_affine(whole) };
                filmed_rare = ScopeRare { shift: Some(&turned), ..inner.rare_or_empty() };
                filmed = Some(Scope { clip: inverse.bounds(inner.clip), rare: Some(&filmed_rare), ..inner });
                pen.open(Effect::Transform(t));
            }
            let child_scope = filmed.as_ref().unwrap_or(&inner);
            if let Some(copies) = delayed {
                let (cx, cy) = (frame.x + frame.width / 2., frame.y + frame.height / 2.);
                let step = Affine::scaled(copies.scale, copies.scale)
                    .then(Affine::turned(copies.rotation))
                    .then(Affine::moved(copies.offset[0], copies.offset[1]));
                let mut place = Affine::moved(0., 0.);
                let outer_timing = match self {
                    Self::Layout(page) => Some((page.movers.lag, page.movers.tail)),
                    Self::Displayed(_) => None,
                };
                let span = (f64::from(copies.count - 1) * copies.delay).max(0.);
                let start_copy = if copies.opacity(0) > 0. {
                    let before = [pen.into.commands.len(), pen.into.paths.len()];
                    let transform = Affine::moved(-cx, -cy).then(place).then(Affine::moved(cx, cy));
                    let level = pen.level();
                    pen.open(Effect::Replica { transform, opacity: copies.opacity(0) });
                    if let (Self::Layout(page), Some((outer_lag, outer_tail))) = (&mut *self, outer_timing) {
                        page.movers.lag = outer_lag;
                        page.movers.tail = outer_tail + span;
                    }
                    let ties = scope.stage().is_some() && self.effects.has_ties() && has_physics;
                    let ties = ties.then(|| self.open_ties(e, &mut pen));
                    self.show_children(e, kind, child_scope, pen.into);
                    if let Some(ties) = ties {
                        self.close_ties(e, content, ties, pen.into);
                    }
                    if let (Self::Layout(page), Some((outer_lag, outer_tail))) = (&mut *self, outer_timing) {
                        (page.movers.lag, page.movers.tail) = (outer_lag, outer_tail);
                    }
                    pen.close(level);
                    place = place.then(step);
                    let allow_fast = {
                        #[cfg(test)]
                        { !pen.into.skip_fast_replica }
                        #[cfg(not(test))]
                        { true }
                    };
                    if allow_fast
                        && copies.count > 1
                        && !has_physics
                        && outer_timing == Some((0.0, 0.0))
                        && self.repeat_delayed_path(e, copies, [cx, cy], place, step, before, child_scope, grid, &mut pen)
                    {
                        copies.count
                    } else {
                        1
                    }
                } else {
                    copies.count
                };
                for copy in start_copy..copies.count {
                    let opacity = copies.opacity(copy);
                    if opacity <= 0. {
                        break;
                    }
                    let transform = Affine::moved(-cx, -cy).then(place).then(Affine::moved(cx, cy));
                    let level = pen.level();
                    pen.open(Effect::Replica { transform, opacity });
                    if let (Self::Layout(page), Some((outer_lag, outer_tail))) = (&mut *self, outer_timing) {
                        page.movers.lag = outer_lag + f64::from(copy) * copies.delay;
                        page.movers.tail = outer_tail + span;
                    }
                    let ties = scope.stage().is_some() && self.effects.has_ties() && has_physics;
                    let ties = ties.then(|| self.open_ties(e, &mut pen));
                    self.show_children(e, kind, child_scope, pen.into);
                    if let Some(ties) = ties {
                        self.close_ties(e, content, ties, pen.into);
                    }
                    if let (Self::Layout(page), Some((outer_lag, outer_tail))) = (&mut *self, outer_timing) {
                        (page.movers.lag, page.movers.tail) = (outer_lag, outer_tail);
                    }
                    pen.close(level);
                    place = place.then(step);
                }
            } else {
                let ties = scope.stage().is_some() && self.effects.has_ties() && has_physics;
                let ties = ties.then(|| self.open_ties(e, &mut pen));
                self.show_children(e, kind, child_scope, pen.into);
                if let Some(ties) = ties {
                    self.close_ties(e, content, ties, pen.into);
                }
            }
            if self.signs.has_lights() {
                for (lit, color, wake) in self.lights(e) {
                    let [x, y] = inner.origin;
                    let frame = Frame { x: lit.x + x, y: lit.y + y, ..lit };
                    if color[3] > 0. {
                        pen.put(Step::Fill { shell: Shell { frame, radii: [0.; 4], smooth: false }, color });
                    }
                    pen.again(wake);
                }
            }
            if has_physics && scope.stage().is_some() {
                let simulations = pen.into.simulations.clone();
                if let Ok(mut sims) = simulations.lock() {
                    sims.paint_confetti(self.identity(e), content, &self.theme, &mut pen);
                }
            }
            pen.close(above);
            if let Some(index) = group && let Some((range, _)) = pen.into.glass_groups.get_mut(index) {
                range.count = (pen.into.commands.len() as u32).saturating_sub(range.start);
            }
            pen.into.depth -= 1;
            self.leave(outer);
            if matches!(stencil, Some((_, MaskKind::Content))) {
                mask_rare = inner_rare;
                mask_scope = Some((clip, inner.origin, inner.ink));
            }
        }
        if emits_particles {
            pen.put(Step::Control { kind: Kind::Particles, frame });
        }
        pen.close(body);
        if seen && !bare {
            let effects = if has_effects {
                owned_effects.as_deref().or_else(|| self.effects.get(&e).map(Arc::as_ref))
            } else {
                None
            };
            if paint.border > 0.0 || effects.is_some_and(|fx| fx.sides().is_some()) {
                self.edge(e, kind, &paint, effects, shell, shown.as_ref(), grid, &mut pen);
            }
        }
        if seen && matches!(kind, Kind::Scroll | Kind::TokenField) {
            self.put_scroller(e, frame, &mut pen);
        }
        if let Some((group, MaskKind::Content)) = stencil {
            if let Some((mclip, origin, ink)) = mask_scope {
                let mscope = Scope { pass: scope.pass, rare: mask_rare.as_ref(), clip: mclip, origin, ink };
                self.show_stencil(group, e, &mscope, pen.into);
            } else {
                self.show_stencil(group, e, scope, pen.into);
            }
        }
        pen.close(above);
        if rests && let Self::Layout(page) = self {
            page.leave_unseen(e);
        }
        let first = first.min(pen.into.commands.len());
        if let Some((swap, _)) = swap {
            if pen.into.commands.len() == first {
                let effect = Effect::Clip(Shell { frame, radii: [0.; 4], smooth: false });
                pen.put(Step::Group { effect, end: first as u32 + 1 });
            }
            let commands = &pen.into.commands[first..];
            let mut own = commands.iter().filter(|c| c.element == e).map(|c| c.step);
            let snapshot = match own.next() {
                None => Some((frame, false)),
                Some(Step::Group { effect: Effect::Clip(shell), .. })
                    if shell.radii == [0.; 4] && own.next().is_none() => Some((frame, false)),
                Some(Step::Fill { .. }) if commands.first().is_some_and(|c| c.element == e)
                    && own.all(|step| matches!(step, Step::Group { effect: Effect::Clip(_), .. })) => Some((frame, true)),
                _ => None,
            };
            pen.into.swaps.close(swap, pen.into.commands.len(), shell, snapshot);
            let is_live = self.swaps_children(e) && (pen.into.is_shielded() || pen.into.is_layered(e, first));
            pen.into.swaps.table[swap].live = is_live;
            if is_live || pen.into.guarded_before || pen.into.swaps.table[swap].motion.is_some() {
                let Scene { swaps, commands, .. } = &mut *pen.into;
                self.part_swap(e, swap, first, commands, swaps);
            }
        }
        if pen.into.commands.len() == first { pen.into.turn_origins.truncate(first_turn); }
        if is_flat {
            pen.into.cut_commands(first as u32);
            while pen.into.projected_backdrops.pop_if(|at| *at as usize >= first).is_some() {}
            pen.into.glass_groups.truncate(first_group);
            pen.into.glass_group_hosts.truncate(first_group);
            pen.into.glass.truncate(first_glass);
            pen.into.tabs.retain(|tab| (tab.command as usize) < first);
            pen.into.turn_origins.truncate(first_turn);
            pen.into.moving_masks.truncate(first_band);
        } else if !empty(crossing(frame, clip)) && let Some((group, MaskKind::Sweep | MaskKind::Shimmer)) = stencil
            && matches!(pen.into.commands.get(group as usize).map(|c| c.step), Some(Step::Group { effect: Effect::Mask { .. }, .. }))
        {
            pen.into.moving_masks.push(group);
        }
        if is_settling && let Some(row) = self.row_flight(e) {
            pen.close(above_row);
            row.moving_buttons(frame, paint.opacity, |button| {
                let shade = row.shade(button.index);
                play_button(&mut pen, button, shade);
            });
        } else if is_swiped && let Some(row) = self.row_flight(e) {
            row.buttons(frame, |button| {
                let level = pen.into.open.len();
                let mut color = button.color;
                color[3] *= paint.opacity;
                pen.open(Effect::Clip(Shell { frame: button.clip, radii: [0.; 4], smooth: false }));
                pen.put(Step::Fill { shell: button.shell, color });
                play_shade(&mut pen, button.shell, color[3], row.shade(button.index));
                pen.open(Effect::Transform(button.turn));
                for (label, frame, opacity) in button.labels.into_iter().flatten() {
                    if opacity > 0. {
                        let label = RowLabel { opacity: opacity * paint.opacity, ..label.clone() };
                        let turned = pen.into.open.len();
                        if label.flipped {
                            let middle = frame.y + frame.height / 2.;
                            pen.open(Effect::Transform(Affine::moved(0., -middle).then(Affine::scaled(1., -1.)).then(Affine::moved(0., middle))));
                        }
                        pen.into.row_labels.push(label);
                        pen.put(Step::RowLabel { label: pen.into.row_labels.len() as u32 - 1, frame });
                        pen.close(turned);
                    }
                }
                pen.close(level);
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn shift_within(
        &self,
        e: u32,
        kind: Kind,
        own: Frame,
        frame: Frame,
        pose: Option<Affine>,
        outer: Option<&Shift>,
        scale: f64,
    ) -> Shift {
        let Shift { mut t, is_uneven } = *outer.unwrap_or(&Shift::NONE);
        let transparent = kind.transparent();
        let is_fractional = !transparent && self.is_fractional(e);
        if is_fractional && !is_uneven && is_even_affine(t)
            && let Some([bx, by]) = self.fractional_origin(e, [frame.x, frame.y])
        {
            let left = t.a * bx + t.c * by + t.tx;
            let top = t.b * bx + t.d * by + t.ty;
            t.tx += (left * scale).round() / scale - left;
            t.ty += (top * scale).round() / scale - top;
        }
        if let Some(pose) = pose {
            t = pose.then(t);
        }
        if !is_even_affine(t) {
            return Shift { t, is_uneven: false };
        }
        if transparent || !(is_fractional || is_uneven && self.needs_layer(e, kind, own)) {
            return Shift { t, is_uneven };
        }
        let corner = Frame { x: frame.x, y: frame.y, width: 0., height: 0. };
        Shift { t, is_uneven: off_grid(t.bounds(frame), scale) && off_grid(t.bounds(corner), scale) }
    }

    fn find_ties(&self, e: u32, chains: &mut usize, softs: &mut Vec<u32>) {
        for &child in self.layout.tree.children(e) {
            if self.layout.tree.style(child).has(flag::HIDDEN) {
                continue;
            }
            match self.effects.get(&child) {
                Some(fx) if fx.soft().is_some() => softs.push(child),
                Some(fx) if fx.body().is_some() => {
                    *chains += fx.links().iter().flat_map(|links| links.iter()).filter(|link| link.is_chain()).count();
                }
                _ => self.find_ties(child, chains, softs),
            }
        }
    }

    fn open_ties(&self, e: u32, pen: &mut Pen<'_>) -> (usize, Vec<u32>) {
        let (mut chains, mut softs) = (0, Vec::new());
        self.find_ties(e, &mut chains, &mut softs);
        let first = pen.into.commands.len();
        for _ in 0..chains + softs.len() {
            let path = pen.trace(|_| {});
            pen.put(Step::Path { path, frame: Frame::default(), fits: false, fill: None, even_odd: false, stroke: None });
        }
        (first, softs)
    }

    fn close_ties(&self, e: u32, content: Frame, (first, softs): (usize, Vec<u32>), into: &mut Scene) {
        let world = self.identity(e);
        let Scene { simulations, commands, traces, paths, .. } = into;
        let Ok(mut simulations) = simulations.lock() else { return };
        simulations.connect(world, |name| self.anchor(e, name, [0.; 2]));
        let line = |width, color, join| Some(Stroke {
            width,
            color,
            dash: Default::default(),
            phase: 0.,
            trim: None,
            cap: Cap::Round,
            join,
        });
        let mut at = first;
        let mut put = |element: Option<u32>, path, fill, stroke| {
            if let Some(command) = commands.get_mut(at) {
                if let Some(element) = element {
                    (command.element, command.instance) = (element, self.instance_of(element));
                }
                command.step = Step::Path { path: paths.len() as u32, frame: content, fits: false, fill, even_odd: false, stroke };
                paths.push(path);
            }
            at += 1;
        };
        for chain in simulations.chains(world) {
            let path = traces.trace(|tracer| {
                for (index, &point) in chain.points.iter().enumerate() {
                    if index == 0 { tracer.start(point) } else { tracer.line(point) }
                }
            });
            put(None, path, None, line(chain.width, self.theme.color(chain.ink, "secondaryText"), Join::Round));
        }
        for (id, form) in simulations.softs(world) {
            let Some(&element) = softs.iter().find(|&&element| self.identity(element) == id) else { continue };
            let paint = &self.paints[element as usize];
            let shown = self.fill_ink(self.layout.tree.n(element).kind, paint).1;
            let path = traces.trace(|tracer| form.trace(tracer));
            let tint = |color| faded(color, paint.opacity);
            let (fill, stroke) = match form {
                physics::soft::Form::Body(_) => (shown.map(tint), None),
                physics::soft::Form::Particles(..) => (Some(tint(shown.unwrap_or([0., 0., 0., 1.]))), None),
                physics::soft::Form::Edges(_, width) => {
                    let color = shown.unwrap_or_else(|| self.theme.color(Ink::NONE, "systemTeal"));
                    (None, line(width, tint(color), Join::Miter))
                }
            };
            put(Some(element), path, fill, stroke);
        }
    }

    fn anchor(&self, e: u32, name: u32, origin: [f64; 2]) -> Option<loom_physics_2d::math::V2> {
        let mut found = None;
        for &child in self.layout.tree.children(e) {
            if self.effects.get(&child).is_some_and(|fx| fx.body().is_some() || fx.soft().is_some()) {
                continue;
            }
            let node = self.layout.tree.n(child);
            let clear = node.kind.transparent();
            let at = if clear { origin } else { [origin[0] + node.frame.x, origin[1] + node.frame.y] };
            if node.name == name && !clear {
                let [x, y] = self.turn(child).offset;
                let center = [at[0] + node.frame.width / 2. + x, at[1] + node.frame.height / 2. + y];
                found = Some(loom_physics_2d::math::V2::new(center[0] as f32, center[1] as f32));
            }
            found = self.anchor(child, name, at).or(found);
        }
        found
    }

    fn can_hold_exit(&self, e: u32, depth: usize) -> bool {
        let tree = &self.layout.tree;
        depth < MAX_DEPTH && !tree.is_lazy(e)
            && (!self.matching.matches_views || !self.matching.named(e))
            && (tree.n(e).kind != Kind::Media || depth > 0 && self.entrances.timer_pending)
            && tree.children(e).iter().all(|&child| self.can_hold_exit(child, depth + 1))
    }

    fn holds_shapes(&self, e: u32, depth: usize) -> bool {
        let kind = self.layout.tree.n(e).kind;
        depth < MAX_DEPTH && (is_plain(kind) || matches!(kind, Kind::Svg | Kind::Divider))
            && self.layout.tree.children(e).iter().all(|&child| self.holds_shapes(child, depth + 1))
    }

    fn holds_cut(&self, e: u32, depth: usize) -> bool {
        let tree = &self.layout.tree;
        depth < MAX_DEPTH && tree.children(e).iter().any(|&child| {
            !tree.style(child).has(flag::HIDDEN)
                && (self.effects.cuts(child) || tree.n(child).kind.transparent() && self.holds_cut(child, depth + 1))
        })
    }

    fn open_swap(&self, e: u32, scope: &Scope<'_>, frame: Frame, pen: &mut Pen<'_>) -> Option<(usize, bool)> {
        if self.watched.is_empty() || !matches!(self, Self::Layout(_)) { return None }
        let start = pen.into.commands.len();
        let (index, moves) =
            pen.into.swaps.open(self, e, scope.stage()?, start, scope.origin, frame)?;
        if pen.native_cycle() && matches!(self.watched.get(&e), Some(super::Watched::Children { .. })) {
            pen.open(Effect::Composite(frame));
        }
        Some((index, moves))
    }

    #[allow(clippy::too_many_arguments)]
    fn repeat_delayed_path(
        &mut self,
        e: u32,
        copies: super::Replicas,
        [cx, cy]: [f64; 2],
        mut place: Affine,
        step: Affine,
        [first, paths_before]: [usize; 2],
        scope: &Scope<'_>,
        grid: Grid,
        pen: &mut Pen<'_>,
    ) -> bool {
        let Self::Layout(page) = self else { return false };
        let Some(stage) = scope.stage() else { return false };
        if stage.reduces_motion
            || pen.into.depth >= MAX_DEPTH
            || scope.physics().is_some()
            || scope.cube().is_some()
            || scope.chosen().is_some()
            || page.tabs.element().is_some()
            || page.tilts.aims()
            || !page.movers.clocks.is_empty()
            || page.is_layered(e)
            || page.layout.tree.is_lazy(e)
            || scope.presenting() && page.layout.tree.attached_slides(e).is_some()
        {
            return false;
        }
        let &[child] = page.layout.tree.children(e) else { return false };
        let node = page.layout.tree.n(child);
        let (kind, own) = (node.kind, node.frame);
        let paint = page.paints[child as usize];
        if node.kids.count != 0
            || !matches!(kind, Kind::Rect | Kind::Circle | Kind::VStack | Kind::HStack | Kind::ZStack)
            || page.layout.tree.style(child).has(flag::HIDDEN)
            || paint.masks
            || page.is_fractional(child)
            || (!page.watched.is_empty() && page.watched.contains_key(&child))
            || (!page.poses.is_empty() && page.poses.contains_key(&child))
            || page.entrances.pose(child).is_some()
            || page.matching.arriving_frame(child).is_some()
            || page.matching.named(child)
            || (!page.row_flights.is_empty() && page.row_flight(child).is_some())
        {
            return false;
        }
        let Some(fx) = page.effects.get(&child) else { return false };
        let Some(path_data) = fx.path() else { return false };
        if fx.glass().is_some()
            || fx.timing().is_some()
            || fx.shader().is_some()
            || fx.shadow.is_some()
            || fx.plain_shadow != 0.0
            || fx.blur != 0.0
            || fx.mask().is_some()
            || fx.tilt().is_some()
            || fx.emitter().is_some()
            || fx.dust().is_some()
            || fx.backdrop().is_some()
            || fx.morphology().is_some()
            || fx.mixing.is_some()
            || fx.matrix().is_some()
            || fx.scroll_path().is_some()
            || fx.sides().is_some()
            || fx.guarded
            || fx.bends_below
            || fx.one_sided
            || fx.pie().is_some()
            || fx.loading_chart.is_some()
            || fx.sprite().is_some()
            || fx.game_art().is_some()
            || fx.wave().is_some()
            || fx.voice().is_some()
            || fx.timer().is_some()
            || fx.radial().is_some()
            || fx.picker().is_some()
            || fx.checkmark.is_some()
            || fx.segments().is_some()
            || fx.ring().is_some()
            || fx.toggle().is_some()
            || fx.slider().is_some()
        {
            return false;
        }
        let Some(motions) = fx.motions.as_ref() else { return false };
        if motions.scrub.is_some() {
            return false;
        }
        let Some(keys) = motions.keyframes.as_ref() else { return false };
        if !keys.is_only_numbers() {
            return false;
        }
        let Some(motion) = page.movers.motions.get(&child) else { return false };
        if motion.has_running_tracks() {
            return false;
        }
        if page.movers.looped(child).is_some() {
            pen.into.repeat_loops(first, copies, [cx, cy], place, step);
            return true;
        }
        let Some(playing) = motion.playing() else { return false };
        let layer = page.layer(child, own);
        let base_model = page.model(child, kind, &paint, fx, layer);
        let traits = page.traits_with(child, kind, Some(fx));
        let e_instance = page.instance_of(e);
        let child_instance = page.instance_of(child);
        let base_fill = paint.background.or(paint.foreground).shown().map(|ink| page.theme.rgba(ink));
        let edge_color = page.color(paint.border_ink, Named::Separator);
        let dash = if fx.line().dash.is_empty() {
            TableRange::default()
        } else {
            stored(&mut pen.into.dashes, &fx.line().dash)
        };
        let mut path_idx = (pen.into.paths.len() > paths_before).then_some(paths_before as u32);
        let fits = !fx.original_size;
        let even_odd = fx.even_odd;
        let cap = fx.line().cap.unwrap_or_default();
        let join = fx.line().join.unwrap_or_default();
        let base_phase = fx.line().phase;
        let base_trim = fx.line().trim;
        let blur_limit = page.limits.blur;
        let scale = grid.density().max(1.0);
        let shifted = scope.is_shifted();
        let [ox, oy] = scope.origin;
        for copy in 1..copies.count {
            let opacity = copies.opacity(copy);
            if opacity <= 0. {
                break;
            }
            if pen.into.commands.len() >= MAX_LAYERS {
                pen.into.overflow = true;
                break;
            }
            let delay = f64::from(copy) * copies.delay;
            let mut shown = base_model;
            let moved = playing
                .delayed_progress(stage.time - delay, delay)
                .is_some_and(|u| super::motion::play_sample(playing, &traits, &mut shown, &page.theme, blur_limit, u));
            let (shown_opacity, shown_border, shown_trim, shown_phase, shown_turn, shown_frame, shown_blur) = if moved {
                (shown.opacity, shown.border, shown.trim, shown.phase, shown.turn, shown.frame, shown.blur)
            } else {
                (paint.opacity, paint.border, None, None, Turn::STILL, layer, None)
            };
            if moved && !playing.is_still() && !playing.is_paused() {
                pen.again(FRAME);
            }
            if shown_opacity > UNSEEN {
                let mut cmd_frame = Frame { x: shown_frame.x + ox, y: shown_frame.y + oy, ..shown_frame };
                if shifted && !moved && let Some(snapped) = page.snapped_frame(child, cmd_frame, scale) {
                    cmd_frame = snapped;
                }
                if !empty(cmd_frame) {
                    let pose = (shown_turn != Turn::STILL).then(|| page.turned(child, shown_turn, cmd_frame));
                    if pose.is_none_or(|p| p.inverse().is_some()) {
                        let transform = Affine::moved(-cx, -cy).then(place).then(Affine::moved(cx, cy));
                        let rep_idx = pen.into.commands.len();
                        if rep_idx + 5 >= MAX_LAYERS {
                            pen.into.overflow = true;
                            break;
                        }
                        pen.into.commands.push(Command {
                            element: e,
                            instance: e_instance,
                            step: Step::Group { effect: Effect::Replica { transform, opacity }, end: 0 },
                        });
                        let mut groups = 1usize;
                        if let Some(pose) = pose {
                            pen.into.turn_origins.push((pen.into.commands.len(), [cmd_frame.x, cmd_frame.y]));
                            pen.into.commands.push(Command {
                                element: child,
                                instance: child_instance,
                                step: Step::Group { effect: Effect::Transform(pose), end: 0 },
                            });
                            groups += 1;
                        }
                        if shown_opacity != 1.0 {
                            pen.into.commands.push(Command {
                                element: child,
                                instance: child_instance,
                                step: Step::Group { effect: Effect::Opacity(shown_opacity), end: 0 },
                            });
                            groups += 1;
                        }
                        if let Some(blur) = shown_blur.filter(|&b| b > 0.0) {
                            pen.into.commands.push(Command {
                                element: child,
                                instance: child_instance,
                                step: Step::Group { effect: Effect::Blur(blur), end: 0 },
                            });
                            groups += 1;
                        }
                        let path = *path_idx.get_or_insert_with(|| {
                            let idx = pen.into.paths.len() as u32;
                            pen.into.paths.push(super::PathSource::Text(Arc::clone(path_data)));
                            idx
                        });
                        let stroke = (shown_border > 0.0).then(|| Stroke {
                            width: shown_border,
                            color: edge_color,
                            dash,
                            phase: shown_phase.unwrap_or(base_phase),
                            trim: shown_trim.or(base_trim),
                            cap,
                            join,
                        });
                        pen.into.commands.push(Command {
                            element: child,
                            instance: child_instance,
                            step: Step::Path { path, frame: cmd_frame, fits, fill: base_fill, even_odd, stroke },
                        });
                        let end = pen.into.commands.len() as u32;
                        for at in rep_idx..rep_idx + groups {
                            if let Step::Group { end: slot, .. } = &mut pen.into.commands[at].step {
                                *slot = end;
                            }
                        }
                    }
                }
            }
            place = place.then(step);
        }
        true
    }

    fn join_gradient(&self, first: usize, frame: Frame, into: &mut Scene) {
        let Command { element, instance, .. } = into.commands[first];
        let Some(space) = self.effects.get(&element).and_then(|fx| fx.spaced()) else { return };
        if !self.in_vertical_scroll(element) { return; }
        let (name, samples, at) = space.binding();
        if matches!(self.spaces.get(name), Some(super::GradientSource::Host { .. })) {
            return;
        }
        let mut pen = Pen { element, instance, unseen: false, into };
        let height = pen.screen()[1];
        if at.is_some() || height <= 0. || frame.height <= 0. {
            return;
        }
        let mut top = frame.y;
        let mut spacing = height;
        for part in &pen.into.commands[first..] {
            let Step::Shade { shell, .. } = part.step else { return };
            let area = shell.frame;
            if area.x != frame.x || area.width != frame.width || area.height <= 0.
                || (area.y - top).abs() > 1e-6 || shell.radii.iter().any(|&r| r > 0.01)
                || self.effects.get(&part.element).and_then(|fx| fx.spaced()) != Some(space)
            {
                return;
            }
            top = area.y + area.height;
            spacing = spacing.min(area.height / (samples - 1) as f64);
        }
        if (top - frame.y - frame.height).abs() > 1e-6 {
            return;
        }
        pen.into.cut_commands(first as u32);
        pen.into.breaks += 1;
        space.draw_viewport(self, frame, spacing, &mut pen);
    }

    fn show_children(&mut self, e: u32, kind: Kind, scope: &Scope<'_>, into: &mut Scene) {
        let start = into.commands.len();
        let rows = scope.presenting() && kind == Kind::ForEach && self.layout.tree.is_lazy(e);
        let list = rows && self.layout.tree.host_kind(e) == Some(Kind::List);
        let travel = if list && into.records && self.scrollers.shows() && !self.has_headers(e) {
            let y = scope.clip.y - scope.origin[1];
            into.rolling = Some((e, y));
            into.last.rolling.filter(|(last, _)| *last == e && into.keeps).map_or(0., |(_, previous)| y - previous)
        } else { 0. };
        let (pass, full);
        let scope = if list
            && let Some(clip) = self.layout.tree.rows(e).covering_rows(scope.clip, scope.origin[1], travel)
        {
            if into.rolling.is_some_and(|(moving, _)| moving == e) && self.row_drag.is_none() {
                into.coverage = Some((start..start, clip));
            }
            pass = Pass { viewport: Some(scope.visible_clip()), ..*scope.pass };
            full = Scope { pass: &pass, clip, ..*scope };
            &full
        } else {
            scope
        };
        let held = if scope.presenting() { self.held_headers(e) } else { None };
        let below_rare;
        let below;
        let inner = if let Some(held) = &held {
            below_rare = ScopeRare { pinned: held.views(), ..scope.rare_or_empty() };
            below = Scope { rare: Some(&below_rare), ..*scope };
            &below
        } else {
            scope
        };
        let pages = if scope.presenting() && kind == Kind::HScroll { self.layout.tree.attached_slides(e) } else { None };
        into.breaks += usize::from(held.is_some() || pages.is_some());
        let has_tabs = self.tabs.element().is_some();
        if has_tabs && self.tabs.element() != Some(e) {
            self.mark_inside(e, scope.origin, into);
        }
        let picked = if has_tabs { self.tabs.picked() } else { None };
        let slides = self.row_drag.is_some() && self.begin_rows(e, inner, into);
        let carries = kind == Kind::ForEach && scope.transforms() && self.entrances.affects_reach(e) && self.entrances.carries_plates();
        let first = into.order.len();
        let copied = pages.is_some() || self.is_layered(e);
        let kids = self.layout.tree.n(e).kids;
        let seen = if copied {
            self.stack_children(e, pages.as_ref().map(|(ids, len)| &ids[..*len]), &mut into.order);
            0..into.order.len() - first
        } else {
            let bits = self.layout.tree.n(e).bits;
            let ordered = matches!(self, Self::Layout(_))
                && inner.chosen().is_none()
                && scope.cube().is_none()
                && !has_tabs
                && !slides
                && (!scope.transforms() || !self.entrances.affects_reach(e))
                && bits & (bit::REACHED | bit::ROAMS) == bit::REACHED
                && self.reaches[e as usize].ordered
                && !self.reaches[e as usize].layered;
            if ordered {
                let mut clip = inner.reach();
                if scope.stage().is_some() {
                    clip = widened_clip(clip, CULL_MARGIN);
                }
                if empty(clip) {
                    0..0
                } else {
                    let y = clip.y - inner.origin[1];
                    if kind == Kind::ForEach && into.records && !into.changing_width && self.reaches[e as usize].masked
                        && !self.layout.tree.is_lazy(e)
                    {
                        into.masked_window(self, e, y, y + clip.height)
                    } else {
                        self.in_view(e, [0.0, y, 0.0, y + clip.height])
                    }
                }
            } else {
                0..kids.len()
            }
        };
        let inner_pinned = inner.pinned();
        let chosen = scope.chosen();
        let list = matches!(kind, Kind::Scroll | Kind::List);
        let holds_child = inner_pinned.iter().any(|&view| self.layout.tree.n(view).parent == e);
        if !copied && !has_tabs && !slides && !carries && picked.is_none() && !holds_child && chosen.is_none()
            && (!list || self.lists_children(e))
        {
            into.listed += usize::from(list);
            for at in seen {
                let child = self.layout.tree.id(kids, at);
                if !self.paints[child as usize].masks {
                    self.follow(child, inner, into);
                }
            }
        } else {
            let over = if carries { seen.clone() } else { 0..0 };
            for (at, over) in seen.map(|at| (at, false)).chain(over.map(|at| (at, true))) {
                let child =
                    if copied { into.order[first + at] } else { self.layout.tree.id(kids, at) };
                if carries && self.carried_plate(child).is_some() != over {
                    continue;
                }
                if picked != Some(child) && !self.paints[child as usize].masks && (inner_pinned.is_empty() || !inner_pinned.contains(&child)) && chosen.is_none_or(|chosen| self.holds(child, chosen)) {
                    let ink = if copied { self.inherited_ink(child, e, inner.ink) } else { inner.ink };
                    if has_tabs {
                        self.mark_below(child, scope.origin, into);
                    }
                    if over {
                        self.show_carried_plate(child, inner, into);
                    }
                    if slides {
                        self.slide_row(child, &Scope { ink, ..*inner }, into);
                    } else if ink == inner.ink {
                        self.follow(child, inner, into);
                    } else {
                        self.follow(child, &Scope { ink, ..*inner }, into);
                    }
                }
            }
            into.order.truncate(first);
        }
        if has_tabs {
            self.ink_tabs(e, into);
        }
        if let Some(tab) = picked.filter(|&tab| self.hosts_tab(e, tab)) {
            self.show_picked_tab(e, tab, inner, into);
        }
        for (child, dy) in held.iter().flat_map(|held| held.placed()) {
            let origin = [scope.origin[0], scope.origin[1] + dy + self.movers.updates.scrolled.slide[1]];
            self.compose(child, &Scope { origin, ink: self.inherited_ink(child, e, scope.ink), ..*scope }, into);
        }
        if rows && into.rolling.is_some_and(|(moving, _)| moving == e)
            && let Some((range, _)) = &mut into.coverage && range.start == start
        {
            range.end = into.commands.len();
        }
        if kind == Kind::VStack && start < into.commands.len()
            && matches!(into.commands[start].step, Step::Shade { .. })
            && let Some(&at) = into.open.last()
            && at as usize + 1 == start
            && let Step::Group { effect: Effect::Clip(clip), .. } = into.commands[at as usize].step
            && scope.transform() == Shift::NONE.t
        {
            self.join_gradient(start, clip.frame, into);
        }
    }

    fn show_picked_tab(&mut self, e: u32, tab: u32, scope: &Scope<'_>, into: &mut Scene) {
        let ink = self.inherited_ink(tab, e, scope.ink);
        self.put_picked_tab(tab, scope.origin, &mut Pen { element: tab, instance: self.instance_of(tab), unseen: false, into });
        self.compose(tab, &Scope { ink, ..*scope }, into);
    }

    fn show_stencil(&mut self, group: u32, mask: u32, scope: &Scope<'_>, into: &mut Scene) {
        let now = into.commands.len() as u32;
        if let Step::Group { effect: Effect::Mask { stencil, .. }, .. } = &mut into.commands[group as usize].step {
            *stencil = now;
        }
        let has_content = now > group + 1;
        if has_content || into.exits.leaves_from(mask) {
            into.breaks += usize::from(!has_content);
            into.depth += 1;
            let kids = self.layout.tree.n(mask).kids;
            for index in 0..kids.len() {
                let child = self.layout.tree.id(kids, index);
                if self.paints[child as usize].masks {
                    if has_content && let Self::Layout(page) = self {
                        page.mark_mask_shown(child);
                    }
                    self.compose(child, scope, into);
                }
            }
            into.depth -= 1;
        }
    }

}

impl PageLayout {
    fn cube_side(&self, container: u32, e: u32) -> Option<usize> {
        fn find(page: &PageLayout, parent: u32, e: u32, before: &mut usize) -> bool {
            for &child in page.layout.tree.children(parent) {
                if *before > 1 {
                    return false;
                }
                if page.layout.tree.n(child).kind.transparent() {
                    if find(page, child, e, before) {
                        return true;
                    }
                } else if child == e {
                    return true;
                } else {
                    *before += 1;
                }
            }
            false
        }
        let mut before = 0;
        (find(self, container, e, &mut before) && before < 2).then_some(before)
    }

    pub fn cube_container(&self, e: u32) -> Option<(u32, usize)> {
        let tree = &self.layout.tree;
        if !self.effects.has_cubes() || tree.n(e).kind.transparent() {
            return None;
        }
        let mut container = tree.n(e).parent;
        while container != NIL && tree.n(container).kind.transparent() {
            container = tree.n(container).parent;
        }
        self.effects.get(&container)?.cube()?;
        Some((container, self.cube_side(container, e)?))
    }

    /// The side from the most recent draw, including its independent turn and fade clocks.
    /// Slot matrices act on root coordinates; the drawing command pivots around the side's center.
    pub fn mounted_cube_side(&self, container: u32, side: usize, e: u32, bounds: Frame) -> (Frame, Option<Matrix>, f64) {
        let rest = self.layer(e, self.layout.tree.n(e).frame);
        let shown = self.movers.shown(e).map_or(rest, |shown| shown.frame);
        let local = self.layer(e, self.projected_frame(e));
        let placed = Frame {
            x: bounds.x + shown.x - local.x, y: bounds.y + shown.y - local.y,
            width: (bounds.width + shown.width - local.width).max(0.), height: (bounds.height + shown.height - local.height).max(0.),
        };
        let Some(face) = self.cube_face(container, side, e, shown) else { return (placed, None, 0.) };
        let layer = self.layer(e, placed);
        let anchor = [layer.x + layer.width * 0.5, layer.y + layer.height * 0.5];
        let around = |m: Matrix, [x, y]: [f64; 2]| m.translated(-x, -y, 0.).concat(Matrix::IDENTITY.translated(x, y, 0.));
        let plane = face.matrix.map(|m| around(m, anchor));
        let effects = self.effects.get(&e).map(Arc::as_ref);
        let look = self.tilt_look(e, effects, [layer.width, layer.height], self.layout.scale.max(1.));
        if look.as_ref().is_some_and(|look| !look.is_visible) { return (placed, None, 0.); }
        let pose = look.and_then(|look| look.matrix).map(|m| around(m, self.pivot(e, layer)));
        (placed, pose.map(|m| m.concat(plane.unwrap_or(Matrix::IDENTITY))).or(plane), face.opacity)
    }

    pub(crate) fn resting_cube_side(&self, e: u32) -> Option<Option<Matrix>> {
        let tree = &self.layout.tree;
        let (container, index) = self.cube_container(e)?;
        let cube = self.effects.get(&container)?.cube()?;
        let (own, size) = (tree.n(e).frame, tree.n(container).frame);
        let offset = self.poses.get(&e).map_or([0.; 2], |pose| pose.offset);
        let face = cube.rest(index, self.layer(e, own), offset, [size.width, size.height]);
        Some(face.map(|face| face.matrix.unwrap_or(Matrix::IDENTITY)))
    }

    fn cube_face(&self, container: u32, index: usize, e: u32, frame: Frame) -> Option<super::cube::Face> {
        let cube = self.effects.get(&container)?.cube()?;
        let size = self.layout.tree.n(container).frame;
        let offset = self.poses.get(&e).map_or([0.; 2], |pose| pose.offset);
        self.cubes.face(container, cube, index, frame, offset, [size.width, size.height])
    }

    pub(crate) fn clips_children(&self, e: u32, kind: Kind) -> bool {
        self.clips_children_with(e, kind, self.effects.get(&e).map(Arc::as_ref))
    }

    pub(crate) fn clips_children_with(&self, e: u32, kind: Kind, effects: Option<&Effects>) -> bool {
        let is_glass = effects.is_some_and(|fx| fx.glass().is_some_and(|g| g.lens || g.baked));
        let scrolls = matches!(kind, Kind::Scroll | Kind::HScroll);
        let clips = (self.paints[e as usize].clips || kind == Kind::InfiniteProgress) && !is_glass;
        (scrolls || clips) && effects.is_none_or(|effects| effects.path().is_none() && effects.plain_shadow == 0.0)
    }

    fn put_dust(&self, e: u32, dust: super::media_dust::MediaDust, frame: Frame, clip: Frame, stage: Option<Stage>, pen: &mut Pen<'_>) {
        let id = self.identity(e);
        let mut fade = pen.into.dusts.remove(&id).unwrap_or_else(|| super::media_dust::Fade::new(dust));
        let opacity = fade.follow(dust, stage.map_or(0., |stage| stage.time));
        if fade.moves {
            pen.again(FRAME);
        }
        pen.into.dusts.insert(id, fade);
        if opacity <= 0. {
            return;
        }
        let mut holes = Vec::new();
        if !dust.stationary {
            self.cover(e, pen.into, &mut holes);
        }
        let start = pen.into.specks.len() as u32;
        let Scene { specks, dust_clock, .. } = &mut *pen.into;
        let cycle = super::DustLoop { dust, frame, clip, holes, time: dust_clock.now };
        cycle.specks(0., |speck| specks.push(speck));
        let specks = TableRange { start, count: pen.into.specks.len() as u32 - start };
        if self.renders_frames && !pen.unseen {
            pen.into.breaks += 1;
            pen.into.dust_loops.push((pen.into.commands.len(), cycle));
        }
        pen.put(Step::Dust { specks, frame, opacity });
        pen.dusts(self.renders_frames);
    }

    fn cover(&self, parent: u32, scene: &Scene, holes: &mut Vec<Shell>) {
        for &child in self.layout.tree.children(parent) {
            let node = self.layout.tree.n(child);
            if self.layout.tree.style(child).has(flag::HIDDEN) {
                continue;
            }
            if node.kind.transparent() {
                self.cover(child, scene, holes);
                continue;
            }
            let shown = self.movers.shown(child);
            let effects = self.effects.get(&child).map(|effects| &**effects);
            let paint = &self.paints[child as usize];
            if shown.map_or(paint.opacity, |shown| shown.opacity) <= UNSEEN || effects.is_some_and(|fx| self.shows_back(child, fx)) {
                continue;
            }
            let frame = shown.map_or_else(|| self.layer(child, node.frame), |shown| shown.frame);
            let body = effects.is_some_and(|fx| fx.has_body()).then(|| self.identity(child));
            if body.is_some_and(|key| scene.broken_body(key)) { continue; }
            let pose = match body.and_then(|key| scene.body_pose(key)) {
                Some([x, y, cos, sin]) => {
                    let turn = Turn { offset: [x, y], angle: sin.atan2(cos).to_degrees(), ..self.turn(child) };
                    Some(self.turned(child, turn, frame))
                }
                None => match shown.map(|shown| shown.turn) {
                    Some(turn) => self.on_path(child, frame, (turn != Turn::STILL).then(|| self.turned(child, turn, frame))),
                    None => self.posed(child, frame),
                },
            };
            let corners = self.shell_radii(child, node.kind, paint, effects, shown.map(Shown::corners), frame);
            let shell = Shell::new(node.kind, frame, corners);
            holes.push(Shell { frame: pose.map_or(frame, |pose| pose.bounds(frame)), ..shell });
        }
    }

    fn divider_edge(&self, e: u32, paint: &Paint, effects: Option<&Effects>, frame: Frame, shown: Option<&Shown>) -> Shell {
        let half = frame.width.min(frame.height).max(0.0) / 2.0;
        let corners = effects.and_then(|effects| self.corners(e, effects));
        let (values, smooth) = match (shown.copied().map(Shown::corners), corners) {
            (Some(moved), _) => (moved.values.map(|radius| radius.min(half)), moved.smooth),
            (_, Some(corners)) => (corners.fitted(frame.width, frame.height), corners.smooth),
            _ => ([paint.radius.clamp(0.0, half); 4], false),
        };
        Shell { frame, radii: values, smooth }
    }

    fn shell_radii(&self, e: u32, kind: Kind, paint: &Paint, effects: Option<&Effects>, moved: Option<Radii>, frame: Frame) -> Radii {
        let half = frame.width.min(frame.height).max(0.0) / 2.0;
        let corners = effects.and_then(|effects| self.corners(e, effects));
        let smooth = corners.is_some_and(|corners| corners.smooth);
        let (values, smooth) = match (kind, moved, corners) {
            (Kind::Divider, ..) => ([0.0; 4], false),
            (Kind::Circle, _, _) => ([half; 4], smooth),
            (_, Some(moved), _) => (moved.values.map(|radius| radius.min(half)), moved.smooth),
            (_, _, Some(corners)) => (corners.fitted(frame.width, frame.height), smooth),
            (_, _, None) if rounds(kind) => ([paint.radius.clamp(0.0, half); 4], false),
            _ => ([0.0; 4], false),
        };
        Radii { values, smooth }
    }

    #[allow(clippy::too_many_arguments)]
    fn open_effects(
        &self,
        opacity: Option<f64>,
        effects: Option<&Effects>,
        shell: Shell,
        blur: f64,
        fade: Option<&super::Loop>,
        shadow_track: Option<&super::Loop>,
        pen: &mut Pen<'_>,
    ) -> Option<(u32, MaskKind)> {
        let e = pen.element;
        if let Some(mixing) = effects.and_then(|effects| effects.mixing) {
            pen.open(Effect::Mix(mixing));
        }
        if let Some(fade) = fade {
            pen.play(fade.clone(), [0.; 2]);
        }
        if let Some(opacity) = opacity {
            pen.open(Effect::Opacity(opacity));
        }
        if blur > 0. {
            if pen.into.bends {
                pen.into.turn_origins.push((pen.into.commands.len(), [shell.frame.x, shell.frame.y]));
            }
            pen.open(Effect::Blur(blur));
        }
        let shadow = effects.and_then(|effects| effects.shadow);
        if let Some(shadow) = shadow.filter(|shadow| shadow.follows_content) {
            let color = faded(self.color(shadow.ink, Named::Black), shadow.opacity);
            if color[3] > 0.0 || pen.native_cycle() {
                if let Some(track) = shadow_track {
                    pen.play(track.clone(), [0.; 2]);
                }
                pen.open(Effect::Shadow { offset: shadow.offset, radius: shadow.radius, color });
            }
        } else if shadow.is_none() && let Some(track) = shadow_track {
            pen.play(track.clone(), [0.; 2]);
            pen.open(Effect::Shadow { offset: [0.; 2], radius: 0., color: [0.; 4] });
        }
        let effects = effects?;
        if let Some(mut filter) = effects.morphology() {
            filter.frame = shell.frame;
            let index = pen.into.filters.len() as u32;
            pen.into.filters.push(filter);
            pen.open(Effect::AlphaFilter(index));
        }
        if let Some(shader) = &effects.shader() {
            let frame = ShaderFrame {
                time: self.movers.time,
                media_offset: self.movers.media_offset,
                reduces_motion: self.movers.is_calm,
                turn: self.movers.paint,
            };
            shader.open(self.view(e), shell, frame, pen);
        }
        let mask_operand = effects.mask()?;
        let kind = mask_operand.kind();
        let group = pen.into.commands.len() as u32;
        let operand = pen.into.masks.len() as u32;
        let mut mask = mask_operand.clone();
        self.movers.apply_mask(e, &mut mask);
        pen.into.masks.push(mask);
        let mut bounds = shell.frame;
        if kind == MaskKind::Shimmer && self.layout.tree.n(e).kind == Kind::Text {
            bounds = Frame {x: bounds.x - 2., y: bounds.y - 3., width: bounds.width + 4., height: bounds.height + 6.};
        }
        if matches!(mask_operand, MaskOperand::Path { .. }) && let Some(line) = self.movers.line_loop(e) {
            pen.play(line.clone(), [0.; 2]);
        }
        pen.open(Effect::Mask { kind, bounds, stencil: u32::MAX, operand });
        Some((group, kind))
    }

    fn play_ripple(&self, ripple: &super::answers::Ripple, shell: Shell, time: f64, pen: &mut Pen<'_>) {
        use super::finite::Tracks;
        let above = pen.level();
        let [x, y] = ripple.center;
        let (x, y) = (x + shell.frame.x, y + shell.frame.y);
        let wave = ripple.wave;
        let r = wave.reach;
        pen.open(Effect::Clip(shell));
        if let Some(end) = wave.end {
            let mut fade = Tracks::default();
            fade.scalar(0, end, loom_motion::RIPPLE_FADE, 1., |t| wave.opacity(end + t));
            pen.play(fade.play(LoopPart::Fade), [0.; 2]);
            pen.open(Effect::Opacity(0.));
        }
        if time < wave.start + loom_motion::RIPPLE_GROWTH {
            let mut grow = Tracks::default();
            grow.scalar(1, wave.start, loom_motion::RIPPLE_GROWTH, r, |t| wave.radius(wave.start + t) / r);
            pen.play(grow.play(LoopPart::Turn), [x, y]);
            pen.open(Effect::Transform(Affine::scaled(1., 1.)));
        }
        let frame = Frame { x: x - r, y: y - r, width: r * 2., height: r * 2. };
        pen.put(Step::Fill { shell: Shell { frame, radii: [r; 4], smooth: false }, color: self.theme.rgba(ripple.ink) });
        pen.close(above);
    }

    fn draw_ripples(&self, e: u32, kind: Kind, mut shell: Shell, pen: &mut Pen<'_>) {
        let frame = shell.frame;
        if !(frame.width > 0.0 && frame.height > 0.0) {
            return;
        }
        if shell.radii == [0.0; 4] {
            match kind {
                Kind::TextField => {
                    let r = 6.0f64.min(frame.width.min(frame.height) * 0.5);
                    shell.radii = [r; 4];
                }
                Kind::SearchField => {
                    let r = (frame.height * 0.5).min(frame.width * 0.5);
                    shell.radii = [r; 4];
                }
                _ => {}
            }
        }
        let time = self.answers.now();
        for ripple in self.answers.ripples(e) {
            if pen.native_cycle() {
                self.play_ripple(ripple, shell, time, pen);
                continue;
            }
            let radius = ripple.wave.radius(time);
            let opacity = ripple.wave.opacity(time);
            if !(radius > 0.0 && opacity > 0.0) {
                continue;
            }
            let mut color = self.theme.rgba(ripple.ink);
            color[3] *= opacity;
            if !(color[3] > 0.0) {
                continue;
            }
            let [cx, cy] = ripple.center;
            let farthest = loom_motion::ripple_radius(
                loom_motion::Point { x: cx, y: cy },
                loom_motion::Rect::new(0.0, 0.0, frame.width, frame.height),
            );
            if radius >= farthest - 0.01 {
                pen.put(Step::Fill { shell, color });
            } else {
                let above = pen.into.open.len();
                pen.open(Effect::Clip(shell));
                let dot = Frame {
                    x: frame.x + cx - radius,
                    y: frame.y + cy - radius,
                    width: radius * 2.0,
                    height: radius * 2.0,
                };
                pen.put(Step::Fill {
                    shell: Shell {
                        frame: dot,
                        radii: [radius; 4],
                        smooth: false,
                    },
                    color,
                });
                pen.close(above);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn surface(
        &self,
        kind: Kind,
        paint: &Paint,
        effects: Option<&Effects>,
        shell: Shell,
        shift: Option<&Shift>,
        corner: Option<f64>,
        moved: Option<Option<Rgba>>,
        edge: Option<Option<Rgba>>,
        pen: &mut Pen<'_>,
    ) {
        let Some(effects) = effects else {
            let color = moved.unwrap_or_else(|| self.fill_ink(kind, paint).1);
            if let Some(color) = color.filter(|color| color[3] > 0.0) {
                pen.put(Step::Fill { shell, color });
            }
            return;
        };
        let theme = &self.theme;
        if let Some(ink) = effects.tilt().as_deref().and_then(|tilt| self.tilts.color(pen.element, tilt)) { pen.put(Step::Fill { shell, color: theme.rgba(ink) }); }
        if let Some(shadow) = effects.shadow
            && !shadow.follows_content
        {
            let color = faded(self.color(shadow.ink, Named::Black), shadow.opacity);
            if color[3] > 0.0 || pen.native_cycle() {
                let (offset, radius) = (shadow.offset, shadow.radius);
                pen.path_shadow(Step::Shadow { shell, offset, radius, color }, self.movers.shadow_loop(pen.element));
            }
        }
        if let Some(path) = &effects.path() {
            let color = edge.flatten().unwrap_or_else(|| self.color(paint.border_ink, Named::Separator));
            let keeps_line = paint.border > 0.0 || paint.border == 0.0 && self.movers.keeps_line_width(&self.layout.tree, pen.element);
            let stroke = keeps_line.then(|| {
                let dash = stored(&mut pen.into.dashes, &effects.line().dash);
                stroke(effects, paint.border, color, dash)
            });
            let index=pen.into.paths.len() as u32;
            let keyed = self.movers.keyed_path(pen.element)
                .filter(|_| !matches!(effects.mask(), Some(MaskOperand::Path { .. })));
            let shown = keyed.or_else(|| self.movers.shown_path(pen.element));
            let fitted = shown.and_then(|shown| super::motion::path_motion::placed(shown, path, shell.frame)).unwrap_or(shell.frame);
            pen.into.paths.push(super::PathSource::Text(shown.unwrap_or(path).clone()));
            let outline = Step::Path {
                path:index,
                frame: if effects.original_size { shell.frame } else { fitted },
                fits: !effects.original_size,
                fill: match (moved, paint.background.or(paint.foreground).shown()) {
                    (Some(Some(color)), _) => Some(color),
                    (_, ink) => ink.map(|ink| theme.rgba(ink)),
                },
                even_odd: effects.even_odd,
                stroke,
            };
            let looped = self.movers.line_loop(pen.element).filter(|_| effects.glass().is_none() && !matches!(effects.mask(), Some(MaskOperand::Path { .. })));
            if let Some(looped) = looped {
                if let Some(end) = self.movers.trim_end(pen.element) { pen.finish_at(end); }
                pen.play(looped.clone(), [0.; 2]);
            }
            if let Some(glass) = effects.glass() {
                if glass.lens { pen.put(outline); }
                pen.path_glass(index, fitted, effects.even_odd, glass, theme);
                if !glass.lens { pen.put(outline); }
            } else {
                pen.put(outline);
            }
            return;
        }
        let shader = effects.shader();
        let mut filled = false;
        if let Some(mut glass) = effects.glass().filter(|_| effects.backdrop().is_none() || pen.into.reduced_transparency) {
            let mut panel = glass.shell(shell);
            let baked = glass.baked && !pen.into.reduced_transparency;
            if baked && empty(panel.frame) {
                return;
            }
            let plain = effects.gradient.is_none() && shader.is_none();
            if glass.lens && shader.is_none() || (baked || glass.force_blur) && plain {
                self.surface_fill(kind, paint, effects, (shell, shift), moved, pen);
                filled = true;
            }
            let start = pen.into.commands.len() as u32;
            let fill = if baked {
                let limit = panel.frame.width.min(panel.frame.height) / 2.;
                let radius = panel.radii[0].min(limit).round();
                glass.radius = Some(radius);
                panel.radii = [radius.min(limit).max(0.); 4];
                let mut color = glass.baked_fill(theme);
                if glass.shadow {
                    let scale = pen.into.shown.map_or(1., |(_, _, grid, _)| grid.density().max(1.));
                    let alpha = if glass.dark { 0.32 } else { 0.13 };
                    pen.put(Step::Shadow { shell: panel, offset: [0., 2. / scale], radius: 5. / scale, color: [0., 0., 0., alpha * color[3]] });
                    color[3] *= 2. - color[3];
                }
                color
            } else {
                let (shadow, fill) = self.flat_coat(pen.into, glass, panel);
                if let Some(shadow) = shadow { pen.put(shadow); }
                fill
            };
            pen.put(Step::Fill { shell: panel, color: fill });
            if glass.border {
                if baked {
                    panel.frame.x -= 0.5;
                    panel.frame.y -= 0.5;
                    panel.frame.width += 1.;
                    panel.frame.height += 1.;
                    panel.radii = panel.radii.map(|r| r + 0.5);
                }
                let color = match (glass.dark, baked) {
                    (true, true) => [1., 1., 1., 0.08],
                    (false, true) => [0., 0., 0., 0.05],
                    (dark, false) => flat_border(dark),
                };
                let stroke = Stroke { width: 0.5, color, dash: TableRange::default(), phase: 0., trim: None,
                    cap: Cap::Butt, join: Join::Miter };
                pen.put(Step::Border { shell: panel, stroke });
            }
            let count = pen.into.commands.len() as u32 - start;
            let mut stored = glass;
            if !baked {
                stored.radius = Some(
                    glass
                        .radius
                        .or(corner)
                        .or((paint.radius > 0.).then_some(paint.radius))
                        .unwrap_or(16.),
                );
            }
            pen.into.glass.push((TableRange { start, count }, stored));
        } else if let Some(filter) = effects.backdrop() {
            if pen.into.reduced_transparency {
                if let Some((shell, color)) = filter.covered(shell, true) {
                    pen.put(Step::Fill { shell, color });
                }
            } else {
                if !pen.into.matrices.is_empty() && pen.into.open.iter().any(|&at|
                    matches!(pen.into.commands.get(at as usize).map(|c| c.step), Some(Step::Group { effect: Effect::Project { .. }, .. }))
                ) {
                    pen.into.projected_backdrops.push(pen.into.commands.len() as u32);
                }
                pen.put(Step::Backdrop { shell, filter: filter.clone() });
            }
        }
        if let Some(shader) = shader {
            let shader_frame = ShaderFrame {
                time: self.movers.time,
                media_offset: self.movers.media_offset,
                reduces_motion: self.movers.is_calm,
                turn: self.movers.paint,
            };
            if shader.replaces_fill() {
                return shader.fill(self.view(pen.element), shell, shader_frame, pen);
            }
            if !filled {
                self.surface_fill(kind, paint, effects, (shell, shift), moved, pen);
            }
            shader.fill(self.view(pen.element), shell, shader_frame, pen);
        } else if !filled {
            self.surface_fill(kind, paint, effects, (shell, shift), moved, pen);
        }
    }

    fn in_vertical_scroll(&self, element: u32) -> bool {
        let tree = &self.layout.tree;
        std::iter::successors(tree.host(element), |&e| tree.host(e)).any(|e| tree.n(e).kind == Kind::Scroll)
    }

    fn surface_fill(
        &self,
        kind: Kind,
        paint: &Paint,
        effects: &Effects,
        (shell, shift): (Shell, Option<&Shift>),
        moved: Option<Option<Rgba>>,
        pen: &mut Pen<'_>,
    ) {
        let theme = &self.theme;
        if let Some(shimmer) = effects.shimmer() {
            let paused = self.pauses_loops(pen.element);
            let time = self.movers.time.map(|now| {
                let clock = pen.into.shimmers.of(self.view(pen.element));
                clock.follow(paused, now);
                clock.time(now) - self.movers.lag
            });
            return shimmer.draw(theme, shell, time, !paused, pen);
        }
        if let Some(wallpaper) = effects.wallpaper() {
            let id = self.identity(pen.element);
            return wallpaper.draw(theme, &self.wallpaper, id, shell, self.movers.loops(), pen);
        }
        if let Some(spaced) = effects.spaced() {
            let (name, samples, at) = spaced.binding();
            let frame = shell.frame;
            let rounded = shell.radii.iter().any(|&r| r > 0.01);
            if at.is_none() && pen.into.native_loops && !self.spaces.contains_key(name) && shift.is_none()
                && frame.height > 0. && pen.screen()[1] > 0.
                && (rounded || self.layout.tree.host_kind(pen.element) != Some(Kind::VStack))
                && self.in_vertical_scroll(pen.element)
            {
                pen.into.breaks += 1;
                let level = pen.level();
                pen.open(Effect::Clip(shell));
                if rounded { pen.open(Effect::Clip(shell)); }
                spaced.draw_viewport(self, frame, frame.height / (samples - 1) as f64, pen);
                return pen.close(level);
            }
            let top = shift.map_or(shell.frame.y, |shift| shift.t.bounds(shell.frame).y);
            return spaced.draw(self, shell, top, pen);
        }
        if let Some(shades) = effects.gradient.as_ref() {
            let gradient = pen.into.gradients.len() as u32;
            let found = self.gradient(pen.element, shades, shell.frame, &mut pen.into.stops);
            pen.into.gradients.push(found);
            return pen.put(Step::Shade { shell, gradient });
        }
        let color = moved.unwrap_or_else(|| self.fill_ink(kind, paint).1);
        if let Some(color) = color.filter(|color| color[3] > 0.0) {
            pen.put(Step::Fill { shell, color });
        }
    }

    fn gradient(&self, e: u32, shades: &Shades, frame: Frame, stops: &mut Vec<(f64, Rgba)>) -> SceneGradient {
        let size = [frame.width, frame.height];
        let first = stops.len();
        let color = |ink: Ink| self.color(ink, Named::Clear);
        if self.movers.keyed_stops(e, shades, &self.theme, stops).is_none() {
            stops.extend(shades.stops.iter().map(|&(at, ink)| (at, color(ink))));
        }
        let spot = |unit: [f64; 2]| [unit[0] * size[0], unit[1] * size[1]];
        let shape = match shades.shape {
            Shape::Conic { center, angle } => GradientShape::Conic {
                center,
                angle: self.movers.keyed_angle(e).unwrap_or(angle),
            },
            Shape::Radial { start, end } => {
                let (from, to) = (spot(start), spot(end));
                let radius = [(to[0] - from[0]).abs(), (to[1] - from[1]).abs()];
                GradientShape::Radial { center: from, radius }
            }
            Shape::Axial { start, end } => {
                let from = spot(start);
                let to = stretched(from, spot(end), size);
                axial(from, to, size, stops, first)
            }
        };
        let count = (stops.len() - first) as u32;
        SceneGradient { shape, stops: TableRange { start: first as u32, count } }
    }

    fn edge(&self, e: u32, kind: Kind, paint: &Paint, effects: Option<&Effects>, mut shell: Shell, shown: Option<&Shown>, grid: Grid, pen: &mut Pen<'_>) {
        if effects.is_some_and(|effects| effects.path().is_some()) {
            return;
        }
        if kind == Kind::Divider {
            shell = self.divider_edge(e, paint, effects, shell.frame, shown);
        }
        let moved = shown.map(|shown| shown.edge.color);
        if let Some(sides) = effects.and_then(Effects::sides) {
            let fits = grid.density().fract() == 0.0;
            let [top, trailing, bottom, leading] = self.placed_sides(e, sides).map(|side| if fits { side } else { grid.line(side) });
            let color = moved.flatten().unwrap_or_else(|| self.color(paint.border_ink, Named::Separator));
            let Frame { x, y, width, height } = shell.frame;
            let (top, leading) = (top.min(height), leading.min(width));
            let (bottom, trailing) = (bottom.min(height - top), trailing.min(width - leading));
            let middle = (height - top - bottom).max(0.0);
            let above = pen.into.open.len();
            if paint.clips && shell.radii != [0.0; 4] {
                pen.open(Effect::Clip(shell));
            }
            if let Some(moving) = self.movers.moving_sides(e) {
                let is_clipped = pen.into.open.iter().any(|&at| {
                    matches!(pen.into.commands[at as usize].step, Step::Group { effect: Effect::Clip(_), .. })
                });
                if is_clipped || moving.inside(shell.frame).nth(1).is_none() {
                    for frame in moving.inside(shell.frame) {
                        pen.put(Step::Fill { shell: Shell { frame, radii: [0.0; 4], smooth: false }, color });
                    }
                } else {
                    let path = pen.trace(|tracer| moving.inside(Frame { x: 0., y: 0., width, height }).for_each(|side| tracer.rect(side)));
                    pen.put(Step::Path { path, frame: shell.frame, fits: false, fill: Some(color), even_odd: false, stroke: None });
                }
                return pen.close(above);
            }
            for (size, frame) in [
                (top, Frame { x, y, width, height: top }),
                (bottom, Frame { x, y: y + height - bottom, width, height: bottom }),
                (leading, Frame { x, y: y + top, width: leading, height: middle }),
                (trailing, Frame { x: x + width - trailing, y: y + top, width: trailing, height: middle }),
            ] {
                if size > 0.0 {
                    let shell = Shell { frame, radii: [0.0; 4], smooth: false };
                    pen.put(Step::Fill { shell, color });
                }
            }
            return pen.close(above);
        }
        if !(paint.border > 0.0) || kind == Kind::Segments {
            return;
        }
        let color = moved.flatten().unwrap_or_else(|| self.color(paint.border_ink, Named::Separator));
        let plain = Effects::default();
        let effects = effects.unwrap_or(&plain);
        let dash = if effects.line().dash.is_empty() {
            TableRange::default()
        } else if let Some(dash) = intervals(&effects.line().dash) {
            stored(&mut pen.into.dashes, &dash)
        } else {
            return;
        };
        let stroke = Stroke { trim: None, ..stroke(effects, paint.border, color, dash) };
        let is_stroked = self.paints[e as usize].border > 0.0 && effects.strokes_border(kind);
        let moving = shown.filter(|shown| is_stroked && (shown.trim.is_some() || shown.line_width.is_some()));
        let track = self.movers.line_loop(e).filter(|_| is_stroked && !matches!(effects.mask(), Some(MaskOperand::Path { .. })));
        if moving.is_none() && track.is_none() && !(self.native_loops && dash.count != 0) {
            if let Some(track) = self.movers.playback(e).and_then(|plan| plan.border.as_ref()) {
                pen.play(track.clone(), [0.; 2]);
            }
            return pen.put(Step::Border { shell, stroke });
        }
        let trim = moving.and_then(|shown| shown.trim);
        let line_width = moving.and_then(|shown| shown.line_width);
        let inset = paint.border / 2.0;
        let bounds = Rect { x: inset, y: inset, width: shell.frame.width - paint.border, height: shell.frame.height - paint.border };
        let limit = bounds.width.min(bounds.height) / 2.0;
        if !(limit > 0.0) {
            return;
        }
        let width = line_width.unwrap_or(paint.border);
        let above = pen.into.open.len();
        if paint.clips && width > paint.border {
            pen.open(Effect::Clip(shell));
        }
        let radii = shell.radii.map(|radius| (radius - inset).max(0.0).min(limit));
        let mut outline = String::new();
        contour(bounds, radii, 0.5522847498307936, |verb, points| {
            outline.push(['M', 'L', 'Q', 'C', 'Z'][usize::from(verb)]);
            for point in points {
                let _ = write!(outline, "{point} ");
            }
        });
        let path = pen.into.paths.len() as u32;
        pen.into.paths.push(super::PathSource::Text(outline.into()));
        let stroke = Stroke { width, trim, cap: Cap::Butt, join: Join::Miter, ..stroke };
        if let Some(track) = track { pen.play(track.clone(), [0.; 2]); }
        pen.put(Step::Path { path, frame: shell.frame, fits: false, fill: None, even_odd: false, stroke: Some(stroke) });
        pen.close(above);
    }

    #[allow(clippy::too_many_arguments)]
    fn put_content(
        &self,
        e: u32,
        kind: Kind,
        paint: &Paint,
        effects: Option<&Effects>,
        frame: Frame,
        ink: Ink,
        grid: Grid,
        clip: Frame,
        scope: &Scope,
        pen: &mut Pen<'_>,
    ) {
        if scope.pass.viewport.is_some() && clip == scope.clip && matches!(kind, Kind::InfiniteProgress | Kind::FireTimer | Kind::Spinner | Kind::RadialProgress) {
            pen.unseen |= !overlaps(frame, scope.visible_clip());
        }
        let frame = if matches!(kind, Kind::Segments | Kind::ColorPicker) { super::list::inset(frame, self.insets(e)) } else { frame };
        if let Some(effects) = effects {
            if let Some(pie) = effects.pie().as_ref() {
                let inks = super::pie::inks(paint, &self.theme);
                let inverse = scope.transform().inverse();
                let pointer = inverse.and_then(|inverse| {
                    let [x, y] = self.tilts.point()?;
                    let local = [
                        inverse.a * x + inverse.c * y + inverse.tx - frame.x,
                        inverse.b * x + inverse.d * y + inverse.ty - frame.y,
                    ];
                    ((0.0..frame.width).contains(&local[0])
                        && (0.0..frame.height).contains(&local[1]))
                    .then_some(local)
                });
                let active = scope.stage().is_none_or(|stage| stage.active);
                let view = self.view(e);
                let (sectors, running) = pen
                    .into
                    .pies
                    .of(view)
                    .sample(pie, inks, frame, pointer, self.movers.loops().filter(|_| !scope.stage().is_some_and(|stage| stage.rests)), active);
                if let Some(inverse) = inverse
                    && pen.into.shown.is_some()
                {
                    let follows = pen.into.pies.of(view).follows();
                    let kept_sectors = if follows && !running {
                        sectors.clone()
                    } else {
                        Vec::new()
                    };
                    pen.into.pie_pointers.push(PiePointer {
                        bounds: PointerBox { frame, inverse },
                        layout: pie.layout(frame),
                        sectors: kept_sectors,
                        follows,
                        moving: running,
                    });
                }
                if running { pen.again(FRAME); }
                let arts = pie.draw(sectors, frame, paint, &self.theme, pen);
                pen.into.pies.of(view).set_arts(arts);
                return;
            }
            if kind == Kind::Chart
                && let Some((legend, progress)) = self.step_scales.leaving_placeholder(e)
            {
                let level = pen.level();
                pen.open(Effect::Opacity(1. - progress));
                super::chart_loading::draw(frame, legend, &self.chart_widths, self.theme.dark, self.movers.loops(), pen);
                pen.close(level);
                pen.open(Effect::Opacity(progress));
                pen.put(Step::Control { kind, frame });
                pen.close(level);
                return;
            }
            if kind == Kind::Chart
                && let Some(animated) = effects.loading_chart
                && let Some(legend) = self.layout.legends.get(&e)
            {
                let time = self.movers.loops().filter(|_| animated);
                return super::chart_loading::draw(frame, legend, &self.chart_widths, self.theme.dark, time, pen);
            }
            if let Some(sprite) = effects.sprite().as_deref() {
                return sprite.draw(frame, grid, self.identity(e), scope.physics().map(|(id, _)| id), self.movers.loops(), pen);
            }
            if let Some(art) = effects.game_art() {
                return art.draw(frame, clip, grid, pen, self.identity(e), scope.stage().is_none());
            }
            if kind == Kind::GlassWave && let Some(wave) = effects.wave().as_deref() {
                if frame.width <= 0. || frame.height <= 0. { return; }
                let ends = wave.colors.map(|ink| self.theme.color(ink.or(paint.foreground), "accent"));
                let state = pen.into.waves.of(self.view(e));
                let active = self.wave_seed.is_some() || self.movers.moves_waves;
                let now = self.movers.time.unwrap_or_default();
                state.instance = pen.instance;
                let moving = state.update(wave.seeded(self.wave_seed), wave.level, ends, now, (self.movers.is_calm, active), frame);
                let (flat, playing) = (state.sample.flat_bar(frame), state.playing(frame, now));
                if let Some(bar) = flat {
                    if moving { pen.again(FRAME); }
                    return bar.draw(pen);
                }
                let first = pen.reached();
                pen.put(Step::Control { kind, frame });
                if moving { pen.plays(first, (None, [frame.x, frame.y]), Playing::Wave(Arc::new(playing)), FRAME); }
                return;
            }
            if kind == Kind::VoiceBlob && let Some(voice) = effects.voice().as_deref() {
                let model = pen.into.voices.of_new(self.view(e), || {
                    pen.into.voice_serial = pen.into.voice_serial.wrapping_add(1);
                    Arc::new(std::sync::Mutex::new(super::voice_blob::Motion::new(pen.into.voice_serial)))
                }).clone();
                let color = self.theme.color(paint.foreground.or(paint.tint), "accent");
                let now = self.movers.time.unwrap_or_default();
                let sample = locked(&model).show(*voice, frame, color, now, self.movers.is_calm);
                if pen.unseen && (locked(&model).shrinking() || sample.reaches_clip(frame, clip)) {
                    pen.unseen = false;
                }
                if sample.has_paths() {
                    pen.into.waves_shown.push((pen.into.commands.len() as u32, self.identity(e).0));
                }
                return sample.draw(model, frame, color, now, pen);
            }
            if kind == Kind::FireTimer && let Some(timer) = effects.timer().as_deref() {
                if !pen.into.presents(self, e) { return; }
                let wall = *pen
                    .into
                    .timer_wall
                    .get_or_insert_with(|| pen.into.timer_wall_override.unwrap_or_else(super::fire_timer::wall));
                let view = self.view(e);
                let mut motion = pen.into.timers.take(view).unwrap_or_default();
                let fallback = self.theme.color(paint.foreground.or(paint.tint), "accent");
                let trusted = self.physics_trust == crate::model::Trust::App;
                let now = self.movers.time.unwrap_or_default();
                let instance = pen.instance;
                timer.draw(&mut motion, instance, view.id, trusted, frame, now, wall, grid, fallback, pen);
                pen.into.timers.put(view, motion);
                return;
            }
            if kind == Kind::RadialProgress && let Some(meter) = effects.radial().cloned() {
                let now = self.movers.loops();
                let paused = self.pauses_loops(e);
                let motion = pen.into.meters.of(self.view(e));
                let (model, spin_time, spins) = motion.sample(meter, frame.width, grid, now, paused);
                let (icons, holes) = (motion.icons(), motion.holes());
                return super::radial::draw(model, spin_time, spins, &icons, holes, frame, paint, &self.theme, now, pen);
            }
            if let Some(text) = effects.picker() {
                let color = pen.into.pickers.of(self.view(e)).show(text);
                return super::color_picker::draw(color, frame, pen);
            }
            if kind == Kind::Image && let Some(on) = effects.checkmark {
                let now = self.movers.loops();
                let mark = pen.into.checkmarks.entry(self.identity(e)).or_default();
                let moves = mark.update(on, now);
                if pen.into.native_loops {
                    if let Some(plan) = now.and_then(|time| mark.playback(time)) { pen.play(plan, [0.; 2]); }
                } else if moves {
                    pen.again(FRAME);
                }
            }
            if let Some(titles) = effects.segments().as_deref() {
                let strip = pen.into.strips.of(self.view(e));
                if let Some(widths) = self.segment_widths.get(&e).filter(|w| w.len() == titles.labels.len()) {
                    strip.place(titles, frame, self.layout.tree.n(e).has(bit::RTL), widths);
                }
                let time = self.movers.loops();
                if pen.into.native_loops {
                    let icons = strip.advance(titles, time);
                    if let Some([_, end]) = strip.interval() { pen.finish_at(end); }
                    if icons { pen.again(FRAME); }
                } else if strip.update(titles, time) { pen.again(FRAME); }
            }
            if let Some(ring) = effects.ring() {
                let color = self.theme.color(paint.foreground.or(paint.tint), "accent");
                let unseen = pen.unseen;
                pen.unseen |= self.movers.clocks.stands(&self.layout.tree, e) || !overlaps(frame, clip);
                ring.draw(
                    self.view(e),
                    frame,
                    color,
                    self.movers.time,
                    self.movers.lag,
                    |t| self.clocked_at(e, t),
                    self.pauses_loops(e),
                    pen,
                );
                pen.unseen = unseen;
                return;
            }
            if let Some(toggle) = effects.toggle() {
                let bounds = super::list::inset(frame, self.insets(e));
                let shown = pen.toggle_position(self.identity(e), toggle.on, toggle.disabled, super::toggle::unit(bounds), self.movers.loops());
                return toggle.draw(bounds, shown, paint, &self.theme, pen);
            }
            if let Some(slider) = effects.slider().as_ref() {
                if !slider.is_linear() {
                    pen.into.bars.take(self.view(e));
                }
                let is_placed = self.native_loops
                    && slider.is_linear()
                    && !self.moves(e)
                    && !self.layout.tree.style(e).has(flag::FRACTIONAL);
                let frame = if is_placed { grid.snapped(frame) } else { frame };
                let motion = self.movers.time.filter(|_| slider.is_linear()).map(|time| {
                    let curve = self.movers.loops()
                        .filter(|_| !self.movers.is_still && !scope.stage().is_some_and(|s| s.rests))
                        .and_then(|_| effects.motions.as_ref().and_then(|m| m.moves())
                            .or_else(|| self.movers.updates.now.map(|update| self.limits.curve(update.curve))));
                    super::linear_bar::Animation {
                        view: self.view(e),
                        time,
                        media: time + self.movers.media_offset,
                        curve,
                        target: if is_placed { frame } else { self.layout.tree.n(e).frame },
                    }
                });
                let unseen = pen.unseen;
                pen.unseen |= empty(crossing(scope.transform().bounds(frame), clip));
                slider.draw(frame, self.insets(e), grid, paint, &self.theme, motion, pen);
                pen.unseen = unseen;
                return;
            }
        }
        if kind == Kind::Spinner {
            let spinner = pen.into.spinners.of(self.view(e));
            let moving = self.movers.time.is_some() && !self.pauses_loops(e);
            let now = spinner.sample(self.movers.time.unwrap_or(0.), !moving);
            let color = self.color(paint.foreground.or(paint.tint), Named::Text);
            return super::spinner::fins(super::list::inset(frame, self.insets(e)), color, now, moving, pen);
        }
        if kind == Kind::CodeField {
            let count = self.layout.tree.style(e).columns.max(1);
            let props = effects.and_then(Effects::code_field);
            let disabled = props.is_some_and(|(_, disabled)| disabled);
            let active = self.active_code(pen.instance);
            let identity = self.identity(e);
            let typed = self.codes.iter().find(|code| code.identity == identity);
            let draft = typed.filter(|code| code.is_draft).map(|code| code.entry.code());
            let text = active
                .map(|(text, _)| text)
                .or(draft.as_deref())
                .or_else(|| props.map(|(text, _)| text))
                .unwrap_or("");
            let caret = active.map(|(_, caret)| caret);
            let now = self.movers.time.unwrap_or(0.);
            let native = pen.into.native_loops && self.movers.time.is_some();
            let digits = pen.into.code_digits.of(self.view(e));
            let wake = digits.update(pen.instance, typed, count, text, caret, active.is_some(), disabled, self.draws_frame, native, now);
            digits.sample.shifts.clear();
            digits.sample.shakes.clear();
            if native {
                digits.sample.shakes.extend(self.signs.cell_shakes(e));
            } else {
                digits.sample.shifts.extend(self.signs.cell_shifts(e));
            }
            let wake = wake.or((!digits.sample.shifts.is_empty()).then_some(FRAME));
            let (outlined, shifts) = (digits.sample.outlined, digits.sample.shifts.clone());
            let tracks = digits.sample.digits.iter().filter_map(|digit| digit.track.as_ref()).chain(digits.sample.shakes.iter().map(|shake| &shake.1));
            let end = tracks.filter_map(super::Loop::cleanup).reduce(f64::min);
            pen.into.breaks += 1;
            if let Some(end) = end {
                pen.finish_at(end);
            }
            if let Some(wake) = wake {
                pen.again(wake);
            }
            let color = self.theme.color(Ink::NONE, "surface");
            for (cell, mut frame) in crate::controls::code_entry::CodeCells::new(frame, count).frames().enumerate() {
                frame.x += shifts.iter().find(|shift| shift.0 == cell).map_or(0., |shift| shift.1);
                if outlined != Some(cell) {
                    let shell = Shell { frame, radii: [10.; 4], smooth: true };
                    pen.put(Step::Fill { shell, color });
                }
            }
        }
        if kind == Kind::TokenField && pen.into.native_loops && let Some(state) = self.token_state(pen.instance) {
            let time = self.movers.time;
            let has_surface = effects.is_some_and(Effects::has_surface);
            let bare = self.layout.tree.style(e).has(flag::BARE_SEARCH);
            let background = if has_surface { [0.; 4] } else { self.theme.color(paint.background, "card") };
            let reduced = self.movers.is_calm;
            let field = pen.into.token_fields.of(self.view(e));
            field.instance = pen.instance;
            (field.sample.bare, field.sample.background) = (bare, background);
            let end = field.update(&state, time, reduced);
            pen.into.breaks += 1;
            if let Some(end) = end {
                pen.finish_at(end);
            }
        }
        if kind == Kind::SearchField && pen.into.native_loops && let Some(state) = self.search_state(pen.instance) {
            let (time, still) = (self.movers.time, self.movers.is_calm);
            let field = pen.into.search_fields.of(self.view(e));
            field.instance = pen.instance;
            let end = field.update(&state, time, still);
            pen.into.breaks += 1;
            if let Some(end) = end {
                pen.finish_at(end);
            }
        }
        if kind == Kind::Text && self.dusts_words(e) {
            pen.into.breaks += 1;
            if !self.words_past_last_line(e) {
                pen.dusts(self.renders_frames);
            }
        }
        match self.content_op(e, kind, paint, frame, ink, grid) {
            Some(op @ Op::Text { .. }) if let Some((world, container)) = scope.physics()
                && let Some(spec) = effects.and_then(|fx| fx.letter_body())
                && let Some(text) = self.letter_text.get(&e).and_then(|layout| layout.text.as_ref()) =>
            {
                let center = container.center(frame);
                let offset = self.turn(e).offset;
                let origin = [center[0] - frame.width / 2. + offset[0], center[1] - frame.height / 2. + offset[1]];
                let sims = pen.into.simulations.clone();
                let shown = sims.lock().is_ok_and(|mut sims| {
                    sims.paint_letters(world, self.identity(e), spec, text, origin, frame, op, pen)
                });
                if !shown { pen.put(Step::Content(op)); }
            }
            Some(Op::Text { frame, color, align }) if let Some(letters) = self.movers.letters(e) => {
                pen.into.breaks += 1;
                self.put_letters(letters, frame, color, align, pen);
            }
            Some(op @ Op::Text { .. }) if self.text_morphing() => {
                pen.into.breaks += usize::from(self.text_morph(e).is_some());
                pen.put(Step::Content(op));
            }
            Some(op) => pen.put(Step::Content(op)),
            None if matches!(kind, Kind::TextField | Kind::SearchField | Kind::TokenField) => {
                let own = self.layout.tree.n(e).frame;
                if !pen.into.native_loops && self.search_is_loading(e) {
                    self.search_spinner(e, Frame { width: own.width, height: own.height, ..frame }, ink, pen);
                }
                pen.put(Step::Control { kind, frame: Frame { width: own.width, height: own.height, ..frame } });
            }
            None => {
                let mut above = if kind == Kind::Media { e } else { NIL };
                while above != NIL {
                    if let Some(end) = self.movers.looped(above).and_then(|run| run.ends_after(self.movers.time?)) { pen.finish_at(end); }
                    above = self.layout.tree.n(above).parent;
                }
                pen.put(Step::Control { kind, frame });
            }
        }
    }

    fn search_spinner(&self, e: u32, field: Frame, ink: Ink, pen: &mut Pen<'_>) {
        let size = crate::controls::Point { x: field.width, y: field.height };
        let place = crate::controls::search::Layout { size, ..Default::default() }.spinner();
        let x = if self.layout.tree.n(e).has(bit::RTL) { field.width - place.x - place.width } else { place.x };
        let frame = Frame { x: field.x + x, y: field.y + place.y, ..place };
        let moving = self.movers.time.is_some() && !self.pauses_loops(e);
        let now = pen.into.spinners.of(self.view(e)).sample(self.movers.time.unwrap_or(0.), !moving);
        super::spinner::fins(frame, self.color(ink, Named::Text), now, moving, pen);
    }

    fn put_letters(&self, letters: &super::ShownLetters, frame: Frame, color: Rgba, align: Align, pen: &mut Pen<'_>) {
        if letters.text.is_empty() {
            return;
        }
        let text = pen.into.letters.len() as u32;
        pen.into.letters.push(letters.text.clone());
        let mut put = |copy, opacity: f64, offset, color| {
            if opacity <= 0. {
                return;
            }
            let above = pen.into.open.len();
            if opacity < 1. {
                pen.open(Effect::Opacity(opacity));
            }
            pen.put(Step::Letters { text, copy, frame: Frame { y: frame.y + offset, ..frame }, color, align });
            pen.close(above);
        };
        put(0, letters.opacity, 0., color);
        let Some((_, ink)) = letters.color else { return };
        let ink = self.theme.color(ink, "secondary");
        for (copy, &[offset, opacity]) in (1..).zip(&letters.copies) {
            put(copy, opacity, offset, ink);
        }
    }
}

fn flat_around(matrix: &loom_motion::transforms::Matrix, [x, y]: [f64; 2]) -> Affine {
    let [a, b, c, d, tx, ty] = matrix.flattened(Default::default()).0;
    Affine::moved(-x, -y).then(Affine { a, b, c, d, tx, ty }).then(Affine::moved(x, y))
}

fn projected_plane(matrix: &loom_motion::transforms::Matrix, frame: Frame, anchor: [f64; 2], corners: bool) -> Affine {
    let [x, y] = anchor;
    let (w, h) = (frame.width, frame.height);
    let (u, v) = (frame.x - x, frame.y - y);
    let m = matrix.0;
    if !corners || w <= 0. || h <= 0. || (m[3] == 0. && m[7] == 0.) {
        let point = if corners { loom_motion::Point::default() } else { loom_motion::Point { x: u + w / 2., y: v + h / 2. } };
        let [a, b, c, d, tx, ty] = matrix.flattened(point).0;
        return Affine::moved(-x, -y).then(Affine { a, b, c, d, tx, ty }).then(Affine::moved(x, y));
    }
    let fit = |i: usize| {
        let project = |a: f64, b: f64| {
            (a * m[i] + b * m[i + 4] + m[i + 12]) / (a * m[3] + b * m[7] + m[15]).max(0.01)
        };
        let (tl, tr, bl, br) = (project(u, v), project(u + w, v), project(u, v + h), project(u + w, v + h));
        ((tr + br - tl - bl) / (2. * w), (bl + br - tl - tr) / (2. * h), (tl + tr + bl + br) / 4.)
    };
    let (a, c, dx) = fit(0);
    let (b, d, dy) = fit(1);
    Affine::moved(-frame.x - w / 2., -frame.y - h / 2.).then(Affine { a, b, c, d, tx: x + dx, ty: y + dy })
}

fn is_flat_matrix(matrix: &loom_motion::transforms::Matrix) -> bool {
    let m = matrix.0;
    m[3] == 0. && m[7] == 0. && m[15] == 1.
}

fn stored(dashes: &mut Vec<f64>, dash: &[f64]) -> TableRange {
    if dash.is_empty() {
        return TableRange::default();
    }
    let start = dashes.len() as u32;
    dashes.extend_from_slice(dash);
    TableRange { start, count: dash.len() as u32 }
}

fn stroke(effects: &Effects, width: f64, color: Rgba, dash: TableRange) -> Stroke {
    let line = &effects.line();
    let (cap, join) = (line.cap.unwrap_or_default(), line.join.unwrap_or_default());
    Stroke { width, color, dash, phase: line.phase, trim: line.trim, cap, join }
}

mod effect_table;
pub(crate) use effect_table::EffectTable;

#[test]
fn border_dash_intervals_keep_the_parity_of_gaps_and_solid_edges() {
    assert_eq!(intervals(&[]), Some(vec![]));
    assert_eq!(intervals(&[6., 4.]), Some(vec![6., 4.]));
    assert_eq!(intervals(&[6., 0., 4., 8.]), Some(vec![10., 8.]));
    assert_eq!(intervals(&[6., 4., 0., 4.]), Some(vec![6., 8.]));
    assert_eq!(intervals(&[6., 0.]), Some(vec![]));
    assert_eq!(intervals(&[0., 4.]), None);
    assert_eq!(intervals(&[0., 2., 0., 4.]), None);
    assert_eq!(intervals(&[6., 0., 4.]), Some(vec![10., 10.]));
}

#[test]
fn baked_glass_limits_the_radius_before_rounding_and_clamps_the_outline() {
    for (width, radius, radii, outline, rim) in [
        (15., Some(100.), [0.; 4], 7.5, 8.),
        (20., None, [16., 0., 0., 0.], 10., 10.),
    ] {
        let mut effects = Effects::default();
        effects.extra_mut().glass = Some(Box::new(super::GlassStyle {
            baked: true, lens: false, dark: false, follows_system: false, radius,
            tint: None, strength: 0.3, border: true, shadow: false, force_blur: false,
            custom_tint: false, clip: false, clear: false,
            outline_blur: None, lens_depth: None, elevation: None, flatten: None, clarity: None,
        }));
        let frame = Frame { width, height: 88., ..Default::default() };
        let corners = Corners { radii, smooth: false, proportional: true, is_stroked: false };
        let shell = Shell { frame, radii: corners.fitted(width, frame.height), smooth: false };
        let mut scene = Scene::default();
        let mut pen = Pen { element: 0, instance: 0, unseen: false, into: &mut scene };
        PageLayout::default().surface(Kind::Rect, &Paint::default(), Some(&effects), shell, None, None, Some(None), None, &mut pen);
        let Step::Fill { shell, .. } = scene.commands[0].step else { panic!("missing glass fill") };
        assert_eq!(shell.radii, [outline; 4]);
        assert_eq!(scene.glass[0].1.radius, Some(rim));
    }
}

#[test]
fn static_plain_layer_fast_path_matches_full_compose_and_effect_predicates() {
    let mut fx = Effects::default();
    fx.corners = Some(Corners { radii: [12., 12., 12., 12.], smooth: true, proportional: false, is_stroked: false });
    assert!(fx.is_plain_static());
    assert!(!fx.opens_group());
    assert!(!fx.has_surface());
    assert!(!fx.is_impure());

    let mut blurred = fx.clone();
    blurred.blur = 4.0;
    assert!(!blurred.is_plain_static());
    assert!(blurred.opens_group());

    let mut shadowed = fx.clone();
    shadowed.shadow = Some(super::effects::Shadow {
        ink: Ink::NONE,
        opacity: 0.5,
        radius: 6.0,
        offset: [0., 2.],
        follows_content: false,
    });
    assert!(!shadowed.is_plain_static());
    assert!(shadowed.has_surface());
    assert!(!shadowed.opens_group());

    let mut content_shadow = shadowed.clone();
    content_shadow.shadow.as_mut().unwrap().follows_content = true;
    assert!(content_shadow.opens_group());
    assert!(!content_shadow.has_surface());

    let mut mixed = fx.clone();
    mixed.mixing = Some(Mixing::Copy);
    assert!(!mixed.is_plain_static());
    assert!(mixed.opens_group());
    assert!(mixed.is_impure());

    let mut one_sided = fx.clone();
    one_sided.one_sided = true;
    assert!(!one_sided.is_plain_static());

    let mut extra_glass = fx.clone();
    extra_glass.extra_mut().glass = Some(Box::new(super::GlassStyle {
        baked: false, lens: false, dark: false, follows_system: false, radius: Some(8.),
        tint: None, strength: 0.3, border: false, shadow: false, force_blur: false,
        custom_tint: false, clip: false, clear: false,
        outline_blur: None, lens_depth: None, elevation: None, flatten: None, clarity: None,
    }));
    assert!(!extra_glass.is_plain_static());
    assert!(extra_glass.has_surface());
    assert!(extra_glass.is_impure());

    let hex = include_str!("../../tests/fixtures/scene-moves.txt").trim();
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect();
    let doc = crate::document::decode(&bytes, crate::binary::DecodeProfile::Bundled).unwrap();
    let mut session = crate::session::Session::open_with_state(doc, crate::model::Trust::App, &[]).unwrap();
    struct FixedText;
    impl crate::layout::page::TextHost for FixedText {
        fn text(&mut self, item: crate::layout::page::TextItem<'_>, _: f64) -> crate::layout::engine::TextAnswer {
            crate::layout::engine::TextAnswer {
                size: Size { width: item.text.len() as f64 * 8.0, height: 16.0 },
                reusable: true,
            }
        }
        fn image(&mut self, _: &str) -> Size { Size { width: 16.0, height: 16.0 } }
    }
    let viewport = Size { width: 320.0, height: 480.0 };
    let mut page = PageLayout::default();
    page.show(&mut session, &mut FixedText, viewport).unwrap();
    page.refresh_defaults();
    page.reaches.resize(page.paints.len(), Reach::UNKNOWN);
    let clip = Frame { x: 0., y: 0., width: viewport.width, height: viewport.height };
    let transforms = !page.poses.is_empty() || !page.watched.is_empty()
        || page.effects.has_scroll_paths() || page.entrances.moves() || page.matching.has_transforms() || !page.row_flights.is_empty() || page.row_drag.is_some();
    let root = page.root();
    let unstaged = Pass {
        viewport: None,
        includes: None,
        stage: None,
        answers: page.answers.targets(),
        grid: Grid::default(),
        presenting: false,
        transforms,
        signs: page.signs.shows(),
    };
    let scope_unstaged = Scope { pass: &unstaged, rare: None, clip, origin: [0.; 2], ink: Ink::NONE };
    let mut full = Scene::default();
    Traversal::Displayed(&page).compose(root, &scope_unstaged, &mut full);
    let mut fast = Scene::default();
    Traversal::Layout(&mut page).compose(root, &scope_unstaged, &mut fast);
    assert!(!fast.commands.is_empty());
    assert_eq!(fast.commands, full.commands);

    let stage = Stage::at(10.0);
    let mut warmed = Scene::default();
    page.scene_at(stage, viewport, Grid::default(), &mut warmed);
    let staged = Pass {
        viewport: None,
        includes: None,
        stage: Some(stage),
        answers: page.answers.targets(),
        grid: Grid::default(),
        presenting: true,
        transforms,
        signs: page.signs.shows(),
    };
    let mut staged_fast = Scene::default();
    Traversal::Layout(&mut page).compose(root, &Scope { pass: &staged, rare: None, clip, origin: [0.; 2], ink: Ink::NONE }, &mut staged_fast);
    let mut staged_rare = Scene::default();
    Traversal::Layout(&mut page).compose(root, &Scope { pass: &staged, rare: Some(&ScopeRare::EMPTY), clip, origin: [0.; 2], ink: Ink::NONE }, &mut staged_rare);
    assert!(!staged_fast.commands.is_empty());
    assert_eq!(staged_fast.commands, staged_rare.commands);
}

#[test]
fn plain_border_fast_path_matches_slow_compose() {
    let hex = include_str!("../../tests/fixtures/scene-moves.txt").trim();
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect();
    let doc = crate::document::decode(&bytes, crate::binary::DecodeProfile::Bundled).unwrap();
    let mut session = crate::session::Session::open_with_state(doc, crate::model::Trust::App, &[]).unwrap();
    struct FixedText;
    impl crate::layout::page::TextHost for FixedText {
        fn text(&mut self, item: crate::layout::page::TextItem<'_>, _: f64) -> crate::layout::engine::TextAnswer {
            crate::layout::engine::TextAnswer {
                size: Size { width: item.text.len() as f64 * 8.0, height: 16.0 },
                reusable: true,
            }
        }
        fn image(&mut self, _: &str) -> Size { Size { width: 16.0, height: 16.0 } }
    }
    let viewport = Size { width: 320.0, height: 480.0 };
    let mut page = PageLayout::default();
    page.show(&mut session, &mut FixedText, viewport).unwrap();
    page.refresh_defaults();
    page.reaches.resize(page.paints.len(), Reach::UNKNOWN);
    let border_ink = page.theme.ink("#ccbb99", false);
    let mut fx = Effects::default();
    fx.corners = Some(Corners { radii: [8., 8., 8., 8.], smooth: true, proportional: false, is_stroked: false });
    let fx = Arc::new(fx);
    for e in 0..page.paints.len() as u32 {
        let kind = page.layout.tree.n(e).kind;
        if matches!(kind, Kind::HStack | Kind::VStack | Kind::ZStack | Kind::Rect) {
            page.paints[e as usize].border = 1.5;
            page.paints[e as usize].border_ink = border_ink;
            if e % 2 == 0 {
                page.paints[e as usize].clips = true;
                page.paints[e as usize].opacity = 0.75;
                if page.effects.get(&e).is_none() {
                    page.effects.insert(e, Arc::clone(&fx));
                }
            }
        }
    }
    let clip = Frame { x: 0., y: 0., width: viewport.width, height: viewport.height };
    let root = page.root();
    let pass = Pass {
        viewport: None,
        includes: None,
        stage: None,
        answers: page.answers.targets(),
        grid: Grid::default(),
        presenting: false,
        transforms: false,
        signs: false,
    };
    let mut fast = Scene::default();
    Traversal::Layout(&mut page).compose(root, &Scope { pass: &pass, rare: None, clip, origin: [0.; 2], ink: Ink::NONE }, &mut fast);
    let mut slow = Scene::default();
    Traversal::Layout(&mut page).compose(root, &Scope { pass: &pass, rare: Some(&ScopeRare::EMPTY), clip, origin: [0.; 2], ink: Ink::NONE }, &mut slow);
    let mut displayed = Scene::default();
    Traversal::Displayed(&page).compose(root, &Scope { pass: &pass, rare: None, clip, origin: [0.; 2], ink: Ink::NONE }, &mut displayed);
    assert!(fast.commands.iter().any(|cmd| matches!(cmd.step, Step::Border { .. })));
    assert_eq!(fast.commands, slow.commands);
    assert_eq!(fast.commands, displayed.commands);
}

#[test]
fn hint_static_gradient_sides_and_image_match_slow_compose() {
    let hex = include_str!("../../tests/fixtures/display-effects.txt").trim();
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect();
    let doc = crate::document::decode(&bytes, crate::binary::DecodeProfile::Bundled).unwrap();
    let mut session = crate::session::Session::open_with_state(doc, crate::model::Trust::App, &[]).unwrap();
    struct FixedText;
    impl crate::layout::page::TextHost for FixedText {
        fn text(&mut self, item: crate::layout::page::TextItem<'_>, _: f64) -> crate::layout::engine::TextAnswer {
            crate::layout::engine::TextAnswer {
                size: Size { width: item.text.len() as f64 * 8.0, height: 16.0 },
                reusable: true,
            }
        }
        fn image(&mut self, _: &str) -> Size { Size { width: 16.0, height: 16.0 } }
    }
    let viewport = Size { width: 320.0, height: 200.0 };
    let mut page = PageLayout::default();
    page.show(&mut session, &mut FixedText, Size { width: 320.0, height: 10000.0 }).unwrap();
    let root = page.root();
    let mut pool: Vec<u32> = (0..session.instances().len())
        .filter_map(|i| page.element(i))
        .filter(|&e| e != root)
        .collect();
    let row = pool.remove(0);
    let avatar = pool.remove(0);
    let icon = pool.remove(0);
    let clipped_icon = pool.remove(0);
    page.effects = Default::default();
    page.layout.tree.m(root).kind = Kind::VStack;
    page.layout.tree.m(row).kind = Kind::HStack;
    page.layout.tree.m(avatar).kind = Kind::Circle;
    page.layout.tree.m(icon).kind = Kind::Image;
    page.layout.tree.m(clipped_icon).kind = Kind::Image;
    for e in [root, row, avatar, icon, clipped_icon] {
        page.paints[e as usize] = Paint::default();
    }
    page.layout.tree.set_children(root, &[row]);
    page.layout.tree.set_children(row, &[avatar, icon, clipped_icon]);
    page.layout.tree.set_children(avatar, &[]);
    page.layout.tree.set_children(icon, &[]);
    page.layout.tree.set_children(clipped_icon, &[]);
    page.layout.tree.put(root, Frame { x: 0., y: 0., width: 320., height: 200. });
    page.layout.tree.put(row, Frame { x: 0., y: 0., width: 320., height: 76. });
    page.layout.tree.put(avatar, Frame { x: 10., y: 13., width: 50., height: 50. });
    page.layout.tree.put(icon, Frame { x: 70., y: 20., width: 14., height: 14. });
    page.layout.tree.put(clipped_icon, Frame { x: 90., y: 20., width: 14., height: 14. });
    page.paints[clipped_icon as usize].clips = true;
    page.paints[clipped_icon as usize].radius = 4.0;
    page.paints[row as usize].border_ink = page.theme.ink("#cccccc", false);
    page.paints[row as usize].background = page.theme.ink("#ffffff", false);
    page.paints[row as usize].radius = 10.0;
    page.paints[row as usize].clips = true;

    let mut fx_sides = Effects::default();
    fx_sides.extra_mut().sides = Some(Box::new([0.0, 0.0, 1.0, 0.0]));
    assert!(fx_sides.is_hint_static());
    assert!(!fx_sides.is_plain_static());
    page.effects.insert(row, Arc::new(fx_sides));

    let ink_a = page.theme.ink("#44aaff", true);
    let ink_b = page.theme.ink("#2266dd", true);
    let mut fx_grad = Effects::default();
    fx_grad.gradient = Some(Shades {
        shape: Shape::Axial { start: [0.5, 0.0], end: [0.5, 1.0] },
        stops: vec![(0.0, ink_a), (1.0, ink_b)],
        given: None,
    });
    assert!(fx_grad.is_hint_static());
    assert!(!fx_grad.is_plain_static());
    page.effects.insert(avatar, Arc::new(fx_grad));

    page.refresh_defaults();
    page.reaches.resize(page.paints.len(), Reach::UNKNOWN);
    let clip = Frame { x: 0., y: 0., width: viewport.width, height: viewport.height };
    for grid in [Grid::default(), Grid { factor: 1.0, backing: 1.5 }] {
        let pass = Pass {
            viewport: None,
            includes: None,
            stage: None,
            answers: page.answers.targets(),
            grid,
            presenting: false,
            transforms: false,
            signs: false,
        };
        let mut fast = Scene::default();
        Traversal::Layout(&mut page).compose(root, &Scope { pass: &pass, rare: None, clip, origin: [0.; 2], ink: Ink::NONE }, &mut fast);
        let mut slow = Scene::default();
        Traversal::Layout(&mut page).compose(root, &Scope { pass: &pass, rare: Some(&ScopeRare::EMPTY), clip, origin: [0.; 2], ink: Ink::NONE }, &mut slow);
        let mut displayed = Scene::default();
        Traversal::Displayed(&page).compose(root, &Scope { pass: &pass, rare: None, clip, origin: [0.; 2], ink: Ink::NONE }, &mut displayed);
        assert!(fast.commands.iter().any(|cmd| matches!(cmd.step, Step::Shade { .. })));
        assert!(fast.commands.iter().any(|cmd| matches!(cmd.step, Step::Content(Op::Picture { .. }))));
        assert_eq!(fast.commands, slow.commands);
        assert_eq!(fast.gradients, slow.gradients);
        assert_eq!(fast.stops, slow.stops);
        assert_eq!(fast.commands, displayed.commands);
        assert_eq!(fast.gradients, displayed.gradients);
        assert_eq!(fast.stops, displayed.stops);
    }
}

#[test]
fn culled_empty_spacer_preserves_scene_seen_while_offscreen_child_breaks() {
    let hex = include_str!("../../tests/fixtures/display-effects.txt").trim();
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect();
    let doc = crate::document::decode(&bytes, crate::binary::DecodeProfile::Bundled).unwrap();
    let mut session = crate::session::Session::open_with_state(doc, crate::model::Trust::App, &[]).unwrap();
    struct FixedText;
    impl crate::layout::page::TextHost for FixedText {
        fn text(&mut self, item: crate::layout::page::TextItem<'_>, _: f64) -> crate::layout::engine::TextAnswer {
            crate::layout::engine::TextAnswer {
                size: Size { width: item.text.len() as f64 * 8.0, height: 16.0 },
                reusable: true,
            }
        }
        fn image(&mut self, _: &str) -> Size { Size { width: 16.0, height: 16.0 } }
    }
    let viewport = Size { width: 300., height: 200. };
    let mut page = PageLayout::default();
    page.show(&mut session, &mut FixedText, Size { width: 300., height: 1000. }).unwrap();
    let root = page.root();
    let mut pool: Vec<u32> = (0..session.instances().len())
        .filter_map(|i| page.element(i))
        .filter(|&e| e != root)
        .collect();
    let visible = pool.remove(0);
    let spacer = pool.remove(0);
    let offscreen = pool.remove(0);
    page.effects = Default::default();
    page.layout.tree.m(root).kind = Kind::VStack;
    page.layout.tree.m(visible).kind = Kind::Rect;
    page.layout.tree.m(spacer).kind = Kind::Spacer;
    page.layout.tree.m(offscreen).kind = Kind::Rect;
    for e in [root, visible, spacer, offscreen] {
        page.paints[e as usize] = Paint::default();
        page.layout.tree.set_children(e, &[]);
    }
    page.paints[visible as usize].background = page.theme.ink("#336699", true);
    page.paints[offscreen as usize].background = page.theme.ink("#5588bb", true);
    page.layout.tree.put(root, Frame { x: 0., y: 0., width: 300., height: 1000. });
    page.layout.tree.put(visible, Frame { x: 10., y: 10., width: 100., height: 40. });
    page.layout.tree.put(spacer, Frame { x: 10., y: 60., width: 0., height: 10. });
    page.layout.tree.put(offscreen, Frame { x: 10., y: 900., width: 100., height: 40. });

    page.layout.tree.set_children(root, &[visible, spacer]);
    page.refresh_defaults();
    page.reaches.resize(page.paints.len(), Reach::UNKNOWN);
    page.layout.tree.forget_reach(root);
    page.reaches[root as usize].scene_seen = NIL;
    page.movers.is_settled = false;
    let stage = Stage::at(1.0);
    let clip = Frame { x: 0., y: 0., width: viewport.width, height: viewport.height };
    let pass = Pass {
        viewport: None,
        includes: None,
        stage: Some(stage),
        answers: page.answers.targets(),
        grid: Grid::default(),
        presenting: false,
        transforms: false,
        signs: false,
    };
    let mut scene = Scene::default();
    scene.records = true;
    Traversal::Layout(&mut page).compose(root, &Scope { pass: &pass, rare: None, clip, origin: [0.; 2], ink: Ink::NONE }, &mut scene);
    assert_eq!(scene.breaks, 0);
    assert_ne!(page.reaches[root as usize].scene_seen, NIL);

    page.layout.tree.set_children(root, &[visible, spacer, offscreen]);
    page.layout.tree.forget_reach(root);
    page.reaches[root as usize].scene_seen = NIL;
    let mut scene_off = Scene::default();
    scene_off.records = true;
    Traversal::Layout(&mut page).compose(root, &Scope { pass: &pass, rare: None, clip, origin: [0.; 2], ink: Ink::NONE }, &mut scene_off);
    assert!(scene_off.breaks > 0);
    assert_eq!(page.reaches[root as usize].scene_seen, NIL);
}

/// One button of a settling row: its tracks are on groups around parts that are drawn as they rest.
fn play_button(pen: &mut Pen<'_>, button: MovingButton<'_>, shade: Option<(Rgba, f64, super::Loop)>) {
    let still = Affine::scaled(1., 1.);
    let level = pen.level();
    if let Some(cut) = button.cut {
        pen.play(cut, [0.; 2]);
    }
    pen.open(Effect::Clip(Shell { frame: button.clip, radii: [0.; 4], smooth: false }));
    let mut opacity = button.opacity;
    if let Some(fade) = button.fade {
        pen.play(fade, [0.; 2]);
        pen.open(Effect::Opacity(std::mem::replace(&mut opacity, 1.)));
    }
    if let Some(slide) = button.slide {
        pen.play(slide, [0.; 2]);
        pen.open(Effect::Transform(still));
    }
    if let Some(scale) = button.scale {
        pen.play(scale, button.pivot);
        pen.open(Effect::Transform(still));
    }
    let mut color = button.color;
    color[3] *= opacity;
    if let Some(fill) = button.fill {
        pen.play(fill, [0.; 2]);
    }
    pen.put(Step::Fill { shell: button.shell, color });
    play_shade(pen, button.shell, opacity, shade);
    pen.open(Effect::Transform(button.turn));
    let mut title_fade = button.title_fade;
    for (at, (label, slide)) in button.labels.into_iter().zip(button.label_slides).enumerate() {
        let Some((label, frame)) = label else { continue };
        let group = pen.level();
        let mut label = RowLabel { opacity, ..label.clone() };
        if at == 1 {
            match title_fade.take() {
                Some(fade) => {
                    pen.play(fade, [0.; 2]);
                    pen.open(Effect::Opacity(button.title_opacity));
                }
                None => label.opacity *= button.title_opacity,
            }
        }
        if let Some(slide) = slide {
            pen.play(slide, [0.; 2]);
            pen.open(Effect::Transform(still));
        }
        if label.flipped {
            let middle = frame.y + frame.height / 2.;
            pen.open(Effect::Transform(Affine::moved(0., -middle).then(Affine::scaled(1., -1.)).then(Affine::moved(0., middle))));
        }
        pen.into.row_labels.push(label);
        pen.put(Step::RowLabel { label: pen.into.row_labels.len() as u32 - 1, frame });
        pen.close(group);
    }
    pen.close(level);
}

fn play_shade(pen: &mut Pen<'_>, shell: Shell, opacity: f64, shade: Option<(Rgba, f64, super::Loop)>) {
    let Some((mut color, rest, fade)) = shade else { return };
    color[3] *= opacity;
    let level = pen.level();
    pen.play(fade, [0.; 2]);
    pen.open(Effect::Opacity(rest));
    pen.put(Step::Fill { shell, color });
    pen.close(level);
}
