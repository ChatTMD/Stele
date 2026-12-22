use super::*;

const STATE: *const u16 = windows_sys::core::w!("Stele.Feedback");
pub(super) const TICK: usize = 0x615;
pub(super) const DURATION: Duration = Duration::from_millis(200);

pub(super) fn enabled() -> bool {
    let mut enabled = 1i32;
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut enabled as *mut i32).cast(),
            0,
        );
    }
    enabled != 0
}

struct Tween {
    from: u32,
    current: u32,
    target: u32,
    start: Instant,
}

impl Tween {
    fn new(color: u32) -> Self {
        Self {
            from: color,
            current: color,
            target: color,
            start: Instant::now(),
        }
    }

    fn advance(&mut self, now: Instant) -> bool {
        if self.current == self.target {
            return false;
        }
        let t = (now.duration_since(self.start).as_secs_f32() / DURATION.as_secs_f32()).min(1.0);
        // Ease in as well as out, so the first tick doesn't flash on hover.
        self.current = blend(self.from, self.target, t * t * (3.0 - 2.0 * t));
        self.current != self.target
    }
}

struct Feedback {
    edit: bool,
    running: bool,
    slots: HashMap<u64, Tween>,
}

pub(super) unsafe fn watch(hwnd: HWND, edit: bool) {
    if hwnd.is_null() || !GetPropW(hwnd, STATE).is_null() {
        return;
    }
    let state = Box::into_raw(Box::new(Feedback {
        edit,
        running: false,
        slots: HashMap::new(),
    }));
    if SetPropW(hwnd, STATE, state.cast()) == 0
        || SetWindowSubclass(hwnd, Some(feedback_proc), 6, state as usize) == 0
    {
        RemovePropW(hwnd, STATE);
        drop(Box::from_raw(state));
    }
}

// A control's first frame always uses its real state. Press feedback is immediate;
// release, hover and focus changes interpolate from the last displayed frame.
pub(super) fn color(hwnd: HWND, slot: u64, target: u32, immediate: bool) -> u32 {
    if hwnd.is_null() {
        return target;
    }
    unsafe {
        let Some(state) = GetPropW(hwnd, STATE).cast::<Feedback>().as_mut() else {
            return target;
        };
        let tween = state
            .slots
            .entry(slot)
            .or_insert_with(|| Tween::new(target));
        if immediate {
            *tween = Tween::new(target);
        } else if tween.target != target {
            tween.from = tween.current;
            tween.target = target;
            tween.start = Instant::now();
            if !state.running {
                state.running = enabled() && SetTimer(hwnd, TICK, 15, None) != 0;
                if !state.running {
                    tween.current = target;
                }
            }
        }
        tween.current
    }
}

pub(super) fn reset_colors(hwnd: HWND) {
    unsafe {
        if let Some(state) = GetPropW(hwnd, STATE).cast::<Feedback>().as_mut() {
            KillTimer(hwnd, TICK);
            state.running = false;
            state.slots.clear();
        }
    }
}

pub(super) fn running(hwnd: HWND) -> bool {
    unsafe {
        GetPropW(hwnd, STATE)
            .cast::<Feedback>()
            .as_ref()
            .is_some_and(|s| s.running)
    }
}

pub(super) fn field(hwnd: HWND, over_surface: bool) -> u32 {
    let target = unsafe {
        if IsWindowEnabled(hwnd) == 0 {
            RAISED
        } else if GetFocus() == hwnd {
            gray(64)
        } else if over_surface {
            gray(60)
        } else if !GetPropW(hwnd, HOVER_PROPERTY).is_null() {
            gray(54)
        } else {
            FIELD
        }
    };
    color(hwnd, 0, target, false)
}

unsafe fn redraw(hwnd: HWND, edit: bool) {
    if edit {
        let parent = GetParent(hwnd);
        let mut bounds = RECT::default();
        GetWindowRect(hwnd, &mut bounds);
        MapWindowPoints(null_mut(), parent, (&mut bounds as *mut RECT).cast(), 2);
        let pad = scale(40, GetDpiForWindow(hwnd) as i32);
        InflateRect(&mut bounds, pad, pad);
        InvalidateRect(parent, &bounds, 0);
    }
    InvalidateRect(hwnd, null(), 0);
}

unsafe extern "system" fn feedback_proc(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    let ptr = data as *mut Feedback;
    let edit = (*ptr).edit;
    if message == WM_NCDESTROY {
        KillTimer(hwnd, TICK);
        RemovePropW(hwnd, STATE);
        drop(Box::from_raw(ptr));
        return DefSubclassProc(hwnd, message, w, l);
    }
    if message == WM_TIMER && w == TICK {
        let now = Instant::now();
        let mut active = false;
        for tween in (*ptr).slots.values_mut() {
            active |= tween.advance(now);
        }
        if !active {
            KillTimer(hwnd, TICK);
            (*ptr).running = false;
        }
        redraw(hwnd, edit);
        return 0;
    }
    if (message == WM_SHOWWINDOW && w == 0) || message == LB_RESETCONTENT {
        reset_colors(hwnd);
    }
    if edit {
        let old = GetPropW(hwnd, HOVER_PROPERTY);
        update_hover(hwnd, message, l);
        if old != GetPropW(hwnd, HOVER_PROPERTY)
            || matches!(message, WM_SETFOCUS | WM_KILLFOCUS | WM_ENABLE)
        {
            redraw(hwnd, true);
        }
    }
    DefSubclassProc(hwnd, message, w, l)
}

// Each edge travels independently between the two button rectangles. Using
// the last rendered positions as the origin keeps rapid reversals continuous.
#[derive(Default)]
pub(super) struct Transition {
    pub value: Cell<f32>,
    flight: Cell<Option<(Instant, f32, f32)>>,
}
impl Transition {
    pub fn start(&self, hwnd: HWND, timer: usize, open: bool) {
        let target = if open { 1. } else { 0. };
        unsafe {
            if enabled() && IsWindowVisible(hwnd) != 0 && SetTimer(hwnd, timer, 15, None) != 0 {
                self.flight
                    .set(Some((Instant::now(), self.value.get(), target)));
            } else {
                self.value.set(target);
                self.flight.set(None);
                KillTimer(hwnd, timer);
            }
        }
    }
    pub fn advance(&self, hwnd: HWND, timer: usize, ms: f32) {
        if let Some((start, from, to)) = self.flight.get() {
            let t = (start.elapsed().as_secs_f32() * 1000. / ms).min(1.);
            self.value.set(from + (to - from) * t * t * (3. - 2. * t));
            if t >= 1. {
                self.value.set(to);
                self.flight.set(None);
            }
        }
        if self.flight.get().is_none() {
            unsafe {
                KillTimer(hwnd, timer);
            }
        }
    }
}

const SLIDE_TIME: Duration = Duration::from_millis(280);

#[derive(Clone, Copy)]
struct Slide {
    start: Instant,
    from: [f32; 2],
    to: f32,
}

impl Slide {
    fn sample(self, t: f32) -> [f32; 2] {
        if t >= 1.0 {
            return [self.to; 2];
        }
        let u = (t / 0.76).min(1.);
        let ease = u * u * (3. - 2. * u);
        let bounce = if t > 0.58 {
            0.018 * (std::f32::consts::PI * (t - 0.58) / 0.42).sin().powi(2)
        } else {
            0.
        };
        let stretch = 0.14 * (std::f32::consts::PI * u).sin().powi(2);
        std::array::from_fn(|i| {
            let distance = self.to - self.from[i];
            let lead = if i == 0 { -stretch } else { stretch };
            self.from[i] + distance * (ease + bounce) + distance.abs() * lead
        })
    }
}

#[derive(Default)]
pub(super) struct Pill {
    edges: Cell<[f32; 2]>,
    slide: Cell<Option<Slide>>,
}

impl Pill {
    pub fn snap(&self, parent: HWND, timer: usize, index: usize) {
        self.edges.set([index as f32; 2]);
        if self.slide.take().is_some() {
            unsafe {
                KillTimer(parent, timer);
            }
        }
    }

    #[cfg(test)]
    pub fn settled_at(&self, index: usize) -> bool {
        self.slide.get().is_none() && self.edges.get() == [index as f32; 2]
    }

    pub fn select(&self, parent: HWND, timer: usize, index: usize) {
        let to = index as f32;
        if self
            .slide
            .get()
            .map_or(self.edges.get() == [to; 2], |slide| slide.to == to)
        {
            return;
        }
        unsafe {
            if enabled() && IsWindowVisible(parent) != 0 && SetTimer(parent, timer, 15, None) != 0 {
                self.slide.set(Some(Slide {
                    start: Instant::now(),
                    from: self.edges.get(),
                    to,
                }));
            } else {
                self.snap(parent, timer, index);
            }
        }
    }

    pub fn advance<const N: usize>(&self, parent: HWND, timer: usize, buttons: [HWND; N]) {
        let Some(slide) = self.slide.get() else {
            return;
        };
        let t = slide.start.elapsed().as_secs_f32() / SLIDE_TIME.as_secs_f32();
        self.edges.set(slide.sample(t));
        unsafe {
            if t >= 1. {
                self.slide.set(None);
                KillTimer(parent, timer);
            }
            for button in buttons {
                InvalidateRect(button, null(), 0);
            }
        }
    }

    // Each native button paints a clipped part of the same track. Resolve the
    // boundaries in device pixels to avoid seams at fractional display scales.
    pub unsafe fn paint<const N: usize>(
        &self,
        p: &Paint,
        buttons: [HWND; N],
        index: usize,
        bounds: RECT,
        glyph: Glyph,
        active: bool,
        pressed: bool,
    ) {
        let hwnd = buttons[index];
        let parts = buttons.map(|button| {
            let mut part = RECT::default();
            GetClientRect(button, &mut part);
            MapWindowPoints(button, hwnd, (&mut part as *mut RECT).cast(), 2);
            part
        });
        let track = rect(parts[0].left, 0, parts[N - 1].right, bounds.bottom);
        let edge = |position: f32, right: bool| {
            let i = (position as usize).min(N - 2);
            let x = |i: usize| if right { parts[i].right } else { parts[i].left };
            x(i) + ((x(i + 1) - x(i)) as f32 * (position - i as f32)).round() as i32
        };
        let pad = p.px(3);
        let [left, right] = self.edges.get();
        let pill = rect(
            edge(left, false) + pad,
            pad,
            edge(right, true) - pad,
            bounds.bottom - pad,
        );
        let height = CONTROL_HEIGHT;
        let (base, well) = if matches!((GetDlgCtrlID(hwnd) - 1) as usize, LIST_MODE | DISK_MODE) {
            (CANVAS, PANEL)
        } else {
            (PANEL, CANVAS)
        };
        fill(p.dc, bounds, base);
        p.solid(track, height, well);
        p.solid(pill, height - 6, gray(68));
        let weight = (1. - ((left + right) * 0.5 - index as f32).abs()).clamp(0., 1.);
        let ink = color(
            hwnd,
            0,
            if pressed {
                gray(166)
            } else if active {
                TEXT
            } else {
                MUTED
            },
            pressed,
        );
        p.action_label(
            bounds,
            &window_text(hwnd),
            glyph,
            13,
            if pressed {
                ink
            } else {
                blend(ink, TEXT, weight)
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pill_stretches_and_settles_in_both_directions() {
        for to in [0., 1.] {
            let slide = Slide {
                start: Instant::now(),
                from: [1. - to; 2],
                to,
            };
            assert_eq!(slide.sample(0.), slide.from);
            let mid = slide.sample(0.38);
            assert!(mid[1] - mid[0] > 0.25);
            let overshoot = (slide.sample(0.79)[0] - to).abs();
            assert!((0.01..0.02).contains(&overshoot));
            assert_eq!(slide.sample(1.), [to; 2]);
            let reverse = Slide {
                from: mid,
                to: 1. - to,
                ..slide
            };
            assert_eq!(reverse.sample(0.), mid);
        }
    }
    #[test]
    fn colors_ease_to_exact_endpoints() {
        let mut tween = Tween::new(BG);
        tween.target = TEXT;
        assert!(tween.advance(tween.start + DURATION / 10));
        assert!(tween.current < blend(BG, TEXT, 0.05));
        assert!(tween.advance(tween.start + DURATION / 2));
        assert_eq!(tween.current, blend(BG, TEXT, 0.5));
        assert!(tween.advance(tween.start + DURATION * 9 / 10));
        assert!(tween.current > blend(BG, TEXT, 0.95));
        assert!(!tween.advance(tween.start + DURATION));
        assert_eq!(tween.current, TEXT);
    }
}
