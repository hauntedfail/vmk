//! Multi-touch touchpad processor turning raw [`TouchEvent`] frames into cursor motion,
//! scrolling, and [`TouchGesture`] keyboard events.
//!
//! Runs locally on the board connected to the touchpad (central or split peripheral).
//! Its outputs are standard [`PointingEvent`] and [`KeyboardEvent`] messages, so split
//! peripherals forward them over the existing split transport without sending raw touch
//! frames across the link.

use embassy_time::{Duration, Instant};
use rmk_macro::processor;
use rmk_types::action::TouchGesture;

use crate::event::{
    Axis, AxisEvent, AxisValType, KeyboardEvent, PointingEvent, TouchContact, TouchEvent, publish_event,
    publish_event_async,
};
use crate::processor::DeadlineProcessor;

/// Configuration for [`TouchProcessor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct TouchProcessorConfig {
    /// Filter incoming [`TouchEvent::device_id`]; also used as [`PointingEvent::device_id`].
    pub device_id: u8,
    /// Touchpad index in the keymap's touch map (`TouchPos::id`).
    pub touchpad_id: u8,
    /// Maximum duration (ms) for a contact session to count as a tap.
    pub tap_max_ms: u64,
    /// Maximum Manhattan displacement (in raw sensor counts) allowed during a tap.
    pub tap_max_move: u16,
    /// Stationary hold duration (ms) before emitting [`TouchGesture::Hold`]. `0` disables hold.
    pub hold_ms: u64,
    /// Window (ms) to wait for a second two-finger tap to become [`TouchGesture::TwoFingerDoubleTap`].
    /// `0` disables double-tap detection and emits [`TouchGesture::TwoFingerTap`] immediately.
    pub two_finger_double_tap_window_ms: u64,
    /// Numerator for 1-finger cursor motion scaling.
    pub cursor_scale_num: i16,
    /// Denominator for 1-finger cursor motion scaling (must be > 0).
    pub cursor_scale_den: i16,
    /// Numerator for 2-finger scroll scaling.
    pub scroll_scale_num: i16,
    /// Denominator for 2-finger scroll scaling (must be > 0).
    pub scroll_scale_den: i16,
    /// Invert horizontal scroll direction.
    pub invert_scroll_x: bool,
    /// Invert vertical scroll direction.
    pub invert_scroll_y: bool,
    /// Emit only the dominant axis (`H` or `V`) on each 2-finger scroll frame.
    pub scroll_dominant_axis_only: bool,
    /// Inter-finger distance delta per [`TouchGesture::PinchIn`]/[`TouchGesture::PinchOut`] step.
    /// `0` disables pinch recognition.
    pub pinch_step: i32,
    /// Cumulative distance delta required before locking a 2-finger gesture into pinch mode.
    pub pinch_deadzone: i32,
    /// Cumulative 3-finger displacement required to trigger a 3-finger swipe. `0` disables swipes.
    pub swipe_threshold: i32,
    /// Cooldown (ms) between consecutive 3-finger swipes.
    pub swipe_throttle_ms: u64,
    /// Release [`TouchGesture::Touch`] as soon as 2-finger scrolling begins (useful when
    /// `Touch` activates a mouse-button layer that shouldn't stay held during scroll).
    pub release_touch_on_scroll: bool,
}

impl Default for TouchProcessorConfig {
    fn default() -> Self {
        Self {
            device_id: 0,
            touchpad_id: 0,
            tap_max_ms: 200,
            tap_max_move: 48,
            hold_ms: 500,
            two_finger_double_tap_window_ms: 0,
            cursor_scale_num: 1,
            cursor_scale_den: 1,
            scroll_scale_num: 1,
            scroll_scale_den: 20,
            invert_scroll_x: false,
            invert_scroll_y: false,
            scroll_dominant_axis_only: true,
            pinch_step: 64,
            pinch_deadzone: 32,
            swipe_threshold: 120,
            swipe_throttle_ms: 1200,
            release_touch_on_scroll: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum TwoFingerMode {
    #[default]
    Undecided,
    Scroll,
    Pinch,
}

/// Processes raw [`TouchEvent`] frames into cursor motion, 2-finger scroll, and touch gestures.
#[processor(subscribe = [TouchEvent], deadline)]
pub struct TouchProcessor {
    config: TouchProcessorConfig,
    /// Whether any finger was active on the previous frame.
    active: bool,
    /// Whether `TouchGesture::Touch` is currently pressed.
    touch_reported: bool,
    /// Whether `TouchGesture::Hold` is currently pressed.
    holding: bool,
    /// Timestamp when the current touch session started.
    session_start: Option<Instant>,
    /// Maximum simultaneous contacts observed in the current touch session.
    max_fingers: u8,
    /// Previous frame's primary finger (for 1-finger tracking).
    prev_single: Option<(usize, TouchContact)>,
    /// Landing position of the first finger (for tap/hold movement check).
    start_single: Option<TouchContact>,
    /// Whether the touch session moved past `tap_max_move`.
    moved: bool,
    /// Previous 2-finger centroid and inter-finger distance.
    prev_two: Option<((i32, i32), i32)>,
    /// Cumulative 2-finger pinch distance change before/during pinch.
    pinch_accum: i32,
    /// Locked 2-finger gesture mode for the current session.
    two_mode: TwoFingerMode,
    /// Previous 3-finger centroid.
    prev_three: Option<(i32, i32)>,
    /// Accumulated 3-finger displacement for swipe recognition.
    swipe_accum: (i32, i32),
    /// Whether a 3-finger swipe fired during this session.
    swiped: bool,
    /// Timestamp of the last 3-finger swipe (for throttling).
    last_swipe: Option<Instant>,
    /// Sub-step remainders for cursor and scroll scaling.
    cursor_rem: (i32, i32),
    scroll_rem: (i32, i32),
    /// Deadline to emit `Hold` if the single finger remains stationary.
    hold_deadline: Option<Instant>,
    /// Deadline to flush a delayed single `TwoFingerTap` when double-tap is enabled.
    two_finger_tap_deadline: Option<Instant>,
}

impl TouchProcessor {
    /// Create a new [`TouchProcessor`] with the given configuration.
    pub fn new(config: TouchProcessorConfig) -> Self {
        Self {
            config,
            active: false,
            touch_reported: false,
            holding: false,
            session_start: None,
            max_fingers: 0,
            prev_single: None,
            start_single: None,
            moved: false,
            prev_two: None,
            pinch_accum: 0,
            two_mode: TwoFingerMode::Undecided,
            prev_three: None,
            swipe_accum: (0, 0),
            swiped: false,
            last_swipe: None,
            cursor_rem: (0, 0),
            scroll_rem: (0, 0),
            hold_deadline: None,
            two_finger_tap_deadline: None,
        }
    }

    async fn emit_gesture(&self, gesture: TouchGesture, pressed: bool) {
        publish_event_async(KeyboardEvent::touch(self.config.touchpad_id, gesture, pressed)).await;
    }

    async fn pulse_gesture(&self, gesture: TouchGesture) {
        self.emit_gesture(gesture, true).await;
        self.emit_gesture(gesture, false).await;
    }

    fn emit_pointing(&self, axis0: Axis, val0: i16, axis1: Axis, val1: i16) {
        if val0 == 0 && val1 == 0 {
            return;
        }
        publish_event(PointingEvent {
            device_id: self.config.device_id,
            axes: [
                AxisEvent {
                    typ: AxisValType::Rel,
                    axis: axis0,
                    value: val0,
                },
                AxisEvent {
                    typ: AxisValType::Rel,
                    axis: axis1,
                    value: val1,
                },
                AxisEvent {
                    typ: AxisValType::Rel,
                    axis: Axis::Z,
                    value: 0,
                },
            ],
        });
    }

    fn scale_with_rem(delta: i32, num: i16, den: i16, rem: &mut i32) -> i16 {
        let den = i32::from(den.max(1));
        let total = delta.saturating_mul(i32::from(num)).saturating_add(*rem);
        let out = total / den;
        *rem = total % den;
        out.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
    }

    fn reset_session(&mut self) {
        self.active = false;
        self.session_start = None;
        self.max_fingers = 0;
        self.prev_single = None;
        self.start_single = None;
        self.moved = false;
        self.prev_two = None;
        self.pinch_accum = 0;
        self.two_mode = TwoFingerMode::Undecided;
        self.prev_three = None;
        self.swipe_accum = (0, 0);
        self.swiped = false;
        self.cursor_rem = (0, 0);
        self.scroll_rem = (0, 0);
        self.hold_deadline = None;
    }

    async fn on_touch_event(&mut self, event: TouchEvent) {
        if event.device_id != self.config.device_id {
            return;
        }

        let now = Instant::now();
        let mut present: [(usize, TouchContact); 5] = [(0, TouchContact::default()); 5];
        let mut count = 0usize;
        for (slot, contact) in event.contacts.iter().enumerate() {
            if let Some(c) = contact {
                present[count] = (slot, *c);
                count += 1;
            }
        }

        if count == 0 {
            self.handle_lift(now).await;
            return;
        }

        if !self.active {
            self.active = true;
            self.session_start = Some(now);
            self.max_fingers = count as u8;
            if !self.touch_reported {
                self.touch_reported = true;
                self.emit_gesture(TouchGesture::Touch, true).await;
            }
            if count == 1 && self.config.hold_ms > 0 {
                self.hold_deadline = Some(now + Duration::from_millis(self.config.hold_ms));
            }
        } else if count as u8 > self.max_fingers {
            self.max_fingers = count as u8;
            if count > 1 {
                self.hold_deadline = None;
            }
        }

        match count {
            1 => self.handle_one_finger(present[0]),
            2 => self.handle_two_fingers(present[0].1, present[1].1).await,
            3 => {
                self.handle_three_fingers(present[0].1, present[1].1, present[2].1, now)
                    .await
            }
            _ => {
                self.prev_single = None;
                self.prev_two = None;
                self.prev_three = None;
                self.hold_deadline = None;
            }
        }
    }

    fn handle_one_finger(&mut self, (slot, contact): (usize, TouchContact)) {
        self.prev_two = None;
        self.prev_three = None;

        // Ignore leftover single-finger frames while lifting out of a multi-finger gesture.
        if self.max_fingers > 1 {
            self.prev_single = Some((slot, contact));
            return;
        }

        let start = *self.start_single.get_or_insert(contact);
        let dist_from_start =
            (i32::from(contact.x) - i32::from(start.x)).abs() + (i32::from(contact.y) - i32::from(start.y)).abs();
        if dist_from_start > i32::from(self.config.tap_max_move) {
            self.moved = true;
            self.hold_deadline = None;
        }

        if let Some((prev_slot, prev)) = self.prev_single
            && prev_slot == slot
        {
            let dx = i32::from(contact.x) - i32::from(prev.x);
            let dy = i32::from(contact.y) - i32::from(prev.y);
            if self.moved || self.holding {
                let out_x = Self::scale_with_rem(
                    dx,
                    self.config.cursor_scale_num,
                    self.config.cursor_scale_den,
                    &mut self.cursor_rem.0,
                );
                let out_y = Self::scale_with_rem(
                    dy,
                    self.config.cursor_scale_num,
                    self.config.cursor_scale_den,
                    &mut self.cursor_rem.1,
                );
                self.emit_pointing(Axis::X, out_x, Axis::Y, out_y);
            }
        }
        self.prev_single = Some((slot, contact));
    }

    async fn handle_two_fingers(&mut self, a: TouchContact, b: TouchContact) {
        self.prev_single = None;
        self.prev_three = None;
        self.hold_deadline = None;

        let cx = (i32::from(a.x) + i32::from(b.x)) / 2;
        let cy = (i32::from(a.y) + i32::from(b.y)) / 2;
        let dist = contact_distance(a, b);

        let Some(((prev_cx, prev_cy), prev_dist)) = self.prev_two else {
            self.prev_two = Some(((cx, cy), dist));
            return;
        };

        let dcx = cx - prev_cx;
        let dcy = cy - prev_cy;
        let ddist = dist - prev_dist;
        self.prev_two = Some(((cx, cy), dist));

        if self.two_mode == TwoFingerMode::Undecided {
            self.pinch_accum += ddist;
            let move_mag = dcx.abs() + dcy.abs();
            if self.config.pinch_step > 0 && self.pinch_accum.abs() >= self.config.pinch_deadzone {
                self.two_mode = TwoFingerMode::Pinch;
                self.moved = true;
            } else if move_mag > i32::from(self.config.tap_max_move) / 4 {
                self.two_mode = TwoFingerMode::Scroll;
                self.moved = true;
                if self.config.release_touch_on_scroll && self.touch_reported {
                    self.touch_reported = false;
                    self.emit_gesture(TouchGesture::Touch, false).await;
                }
            } else {
                return;
            }
        } else if self.two_mode == TwoFingerMode::Pinch {
            self.pinch_accum += ddist;
        }

        match self.two_mode {
            TwoFingerMode::Pinch => {
                let step = self.config.pinch_step.max(1);
                while self.pinch_accum >= step {
                    self.pinch_accum -= step;
                    self.pulse_gesture(TouchGesture::PinchOut).await;
                }
                while self.pinch_accum <= -step {
                    self.pinch_accum += step;
                    self.pulse_gesture(TouchGesture::PinchIn).await;
                }
            }
            TwoFingerMode::Scroll => {
                let (mut sx, mut sy) = if self.config.scroll_dominant_axis_only {
                    if dcx.abs() > dcy.abs() { (dcx, 0) } else { (0, dcy) }
                } else {
                    (dcx, dcy)
                };
                if self.config.invert_scroll_x {
                    sx = -sx;
                }
                if self.config.invert_scroll_y {
                    sy = -sy;
                }
                let out_h = Self::scale_with_rem(
                    sx,
                    self.config.scroll_scale_num,
                    self.config.scroll_scale_den,
                    &mut self.scroll_rem.0,
                );
                let out_v = Self::scale_with_rem(
                    sy,
                    self.config.scroll_scale_num,
                    self.config.scroll_scale_den,
                    &mut self.scroll_rem.1,
                );
                self.emit_pointing(Axis::H, out_h, Axis::V, out_v);
            }
            TwoFingerMode::Undecided => {}
        }
    }

    async fn handle_three_fingers(&mut self, a: TouchContact, b: TouchContact, c: TouchContact, now: Instant) {
        self.prev_single = None;
        self.prev_two = None;
        self.hold_deadline = None;

        let cx = (i32::from(a.x) + i32::from(b.x) + i32::from(c.x)) / 3;
        let cy = (i32::from(a.y) + i32::from(b.y) + i32::from(c.y)) / 3;

        let Some((prev_cx, prev_cy)) = self.prev_three else {
            self.prev_three = Some((cx, cy));
            return;
        };
        self.prev_three = Some((cx, cy));

        self.swipe_accum.0 += cx - prev_cx;
        self.swipe_accum.1 += cy - prev_cy;

        let thresh = self.config.swipe_threshold;
        if thresh <= 0 {
            return;
        }
        if self.swipe_accum.0.abs() < thresh && self.swipe_accum.1.abs() < thresh {
            return;
        }

        self.moved = true;
        if self.config.swipe_throttle_ms > 0
            && let Some(last) = self.last_swipe
            && now.saturating_duration_since(last) < Duration::from_millis(self.config.swipe_throttle_ms)
        {
            self.swipe_accum = (0, 0);
            return;
        }

        let gesture = if self.swipe_accum.0.abs() >= self.swipe_accum.1.abs() {
            if self.swipe_accum.0 > 0 {
                TouchGesture::ThreeFingerSwipeRight
            } else {
                TouchGesture::ThreeFingerSwipeLeft
            }
        } else if self.swipe_accum.1 > 0 {
            TouchGesture::ThreeFingerSwipeDown
        } else {
            TouchGesture::ThreeFingerSwipeUp
        };
        self.swipe_accum = (0, 0);
        self.swiped = true;
        self.last_swipe = Some(now);
        self.pulse_gesture(gesture).await;
    }

    async fn handle_lift(&mut self, now: Instant) {
        if self.holding {
            self.holding = false;
            self.emit_gesture(TouchGesture::Hold, false).await;
        }
        if self.touch_reported {
            self.touch_reported = false;
            self.emit_gesture(TouchGesture::Touch, false).await;
        }

        let is_tap = self.active
            && !self.moved
            && !self.swiped
            && self.two_mode == TwoFingerMode::Undecided
            && self.session_start.is_some_and(|start| {
                now.saturating_duration_since(start) <= Duration::from_millis(self.config.tap_max_ms)
            });
        let fingers = self.max_fingers;
        self.reset_session();

        if !is_tap {
            return;
        }

        match fingers {
            1 => {
                // Cancel any pending two-finger tap by flushing it first.
                if self.two_finger_tap_deadline.take().is_some() {
                    self.pulse_gesture(TouchGesture::TwoFingerTap).await;
                }
                self.pulse_gesture(TouchGesture::Tap).await;
            }
            2 => {
                if self.config.two_finger_double_tap_window_ms == 0 {
                    self.pulse_gesture(TouchGesture::TwoFingerTap).await;
                } else if self.two_finger_tap_deadline.take().is_some() {
                    self.pulse_gesture(TouchGesture::TwoFingerDoubleTap).await;
                } else {
                    self.two_finger_tap_deadline =
                        Some(now + Duration::from_millis(self.config.two_finger_double_tap_window_ms));
                }
            }
            3 => {
                if self.two_finger_tap_deadline.take().is_some() {
                    self.pulse_gesture(TouchGesture::TwoFingerTap).await;
                }
                self.pulse_gesture(TouchGesture::ThreeFingerTap).await;
            }
            _ => {}
        }
    }
}

impl DeadlineProcessor for TouchProcessor {
    fn deadline(&self) -> Option<Instant> {
        match (self.hold_deadline, self.two_finger_tap_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    async fn on_deadline(&mut self) {
        let now = Instant::now();
        if let Some(d) = self.hold_deadline
            && now >= d
        {
            self.hold_deadline = None;
            if self.active && self.max_fingers == 1 && !self.moved && !self.holding {
                self.holding = true;
                self.moved = true;
                self.emit_gesture(TouchGesture::Hold, true).await;
            }
        }
        if let Some(d) = self.two_finger_tap_deadline
            && now >= d
        {
            self.two_finger_tap_deadline = None;
            self.pulse_gesture(TouchGesture::TwoFingerTap).await;
        }
    }
}

fn contact_distance(a: TouchContact, b: TouchContact) -> i32 {
    let dx = i64::from(a.x) - i64::from(b.x);
    let dy = i64::from(a.y) - i64::from(b.y);
    isqrt_u64((dx * dx + dy * dy) as u64) as i32
}

fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = 1u64 << ((64 - n.leading_zeros()).div_ceil(2));
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

#[cfg(test)]
mod tests {
    use embassy_time::MockDriver;

    use super::*;
    use crate::event::{
        KeyboardEvent, KeyboardEventSource, PointingEvent, SubscribableEvent, TOUCH_MAX_CONTACTS, TouchPos,
    };
    use crate::test_support::test_block_on;

    fn advance_time(d: Duration) {
        MockDriver::get().advance(d);
    }

    fn frame(contacts: &[TouchContact]) -> TouchEvent {
        let mut slots = [None; TOUCH_MAX_CONTACTS];
        for (i, c) in contacts.iter().enumerate() {
            slots[i] = Some(*c);
        }
        TouchEvent {
            device_id: 0,
            max: (3072, 2048),
            contacts: slots,
        }
    }

    fn drain_keys<const CAP: usize, const SUBS: usize, const PUBS: usize>(
        sub: &mut embassy_sync::pubsub::Subscriber<'_, crate::RawMutex, KeyboardEvent, CAP, SUBS, PUBS>,
    ) -> Vec<(TouchGesture, bool)> {
        let mut out = Vec::new();
        while let Some(ev) = sub.try_next_message_pure() {
            if let KeyboardEventSource::Touch(TouchPos { gesture, .. }) = ev.source {
                out.push((gesture, ev.pressed));
            }
        }
        out
    }

    fn drain_pointing<const CAP: usize, const SUBS: usize, const PUBS: usize>(
        sub: &mut embassy_sync::pubsub::Subscriber<'_, crate::RawMutex, PointingEvent, CAP, SUBS, PUBS>,
    ) -> Vec<(Axis, i16, Axis, i16)> {
        let mut out = Vec::new();
        while let Some(ev) = sub.try_next_message_pure() {
            out.push((ev.axes[0].axis, ev.axes[0].value, ev.axes[1].axis, ev.axes[1].value));
        }
        out
    }

    #[test]
    fn single_finger_tap_emits_touch_and_tap() {
        let mut proc = TouchProcessor::new(TouchProcessorConfig::default());
        let mut key_sub = KeyboardEvent::subscriber();

        test_block_on(async {
            proc.on_touch_event(frame(&[TouchContact { x: 100, y: 100 }])).await;
            advance_time(Duration::from_millis(50));
            proc.on_touch_event(frame(&[])).await;
        });

        assert_eq!(
            drain_keys(&mut key_sub),
            vec![
                (TouchGesture::Touch, true),
                (TouchGesture::Touch, false),
                (TouchGesture::Tap, true),
                (TouchGesture::Tap, false),
            ]
        );
    }

    #[test]
    fn single_finger_drag_triggers_hold_on_deadline() {
        let mut proc = TouchProcessor::new(TouchProcessorConfig {
            hold_ms: 500,
            ..Default::default()
        });
        let mut key_sub = KeyboardEvent::subscriber();
        let mut ptr_sub = PointingEvent::subscriber();

        test_block_on(async {
            proc.on_touch_event(frame(&[TouchContact { x: 100, y: 100 }])).await;
            advance_time(Duration::from_millis(500));
            proc.on_deadline().await;
            proc.on_touch_event(frame(&[TouchContact { x: 130, y: 110 }])).await;
            proc.on_touch_event(frame(&[])).await;
        });

        assert_eq!(
            drain_keys(&mut key_sub),
            vec![
                (TouchGesture::Touch, true),
                (TouchGesture::Hold, true),
                (TouchGesture::Hold, false),
                (TouchGesture::Touch, false),
            ]
        );
        assert_eq!(drain_pointing(&mut ptr_sub), vec![(Axis::X, 30, Axis::Y, 10)]);
    }

    #[test]
    fn two_finger_scroll_releases_touch_layer_and_emits_wheel() {
        let mut proc = TouchProcessor::new(TouchProcessorConfig {
            scroll_scale_num: 1,
            scroll_scale_den: 20,
            invert_scroll_y: true,
            ..Default::default()
        });
        let mut key_sub = KeyboardEvent::subscriber();
        let mut ptr_sub = PointingEvent::subscriber();

        test_block_on(async {
            proc.on_touch_event(frame(&[
                TouchContact { x: 100, y: 100 },
                TouchContact { x: 200, y: 100 },
            ]))
            .await;
            proc.on_touch_event(frame(&[
                TouchContact { x: 100, y: 140 },
                TouchContact { x: 200, y: 140 },
            ]))
            .await;
            proc.on_touch_event(frame(&[])).await;
        });

        assert_eq!(
            drain_keys(&mut key_sub),
            vec![(TouchGesture::Touch, true), (TouchGesture::Touch, false)]
        );
        assert_eq!(drain_pointing(&mut ptr_sub), vec![(Axis::H, 0, Axis::V, -2)]);
    }

    #[test]
    fn two_finger_double_tap_distinguishes_single_vs_double() {
        let mut proc = TouchProcessor::new(TouchProcessorConfig {
            two_finger_double_tap_window_ms: 250,
            ..Default::default()
        });
        let mut key_sub = KeyboardEvent::subscriber();

        test_block_on(async {
            // Double tap within 250ms -> TwoFingerDoubleTap.
            proc.on_touch_event(frame(&[
                TouchContact { x: 100, y: 100 },
                TouchContact { x: 200, y: 100 },
            ]))
            .await;
            advance_time(Duration::from_millis(40));
            proc.on_touch_event(frame(&[])).await;
            advance_time(Duration::from_millis(100));
            proc.on_touch_event(frame(&[
                TouchContact { x: 100, y: 100 },
                TouchContact { x: 200, y: 100 },
            ]))
            .await;
            advance_time(Duration::from_millis(40));
            proc.on_touch_event(frame(&[])).await;
        });
        let events = drain_keys(&mut key_sub);
        assert!(events.contains(&(TouchGesture::TwoFingerDoubleTap, true)));
        assert!(!events.contains(&(TouchGesture::TwoFingerTap, true)));

        // Single two-finger tap followed by timeout -> TwoFingerTap.
        test_block_on(async {
            proc.on_touch_event(frame(&[
                TouchContact { x: 100, y: 100 },
                TouchContact { x: 200, y: 100 },
            ]))
            .await;
            advance_time(Duration::from_millis(40));
            proc.on_touch_event(frame(&[])).await;
            advance_time(Duration::from_millis(260));
            proc.on_deadline().await;
        });
        let events = drain_keys(&mut key_sub);
        assert!(events.contains(&(TouchGesture::TwoFingerTap, true)));
    }

    #[test]
    fn two_finger_pinch_and_three_finger_swipe_fire_gestures() {
        let mut proc = TouchProcessor::new(TouchProcessorConfig {
            pinch_step: 50,
            pinch_deadzone: 20,
            swipe_threshold: 100,
            swipe_throttle_ms: 1000,
            ..Default::default()
        });
        let mut key_sub = KeyboardEvent::subscriber();

        test_block_on(async {
            // Pinch out (spread by 100 -> 2 PinchOut pulses).
            proc.on_touch_event(frame(&[
                TouchContact { x: 100, y: 100 },
                TouchContact { x: 200, y: 100 },
            ]))
            .await;
            proc.on_touch_event(frame(&[
                TouchContact { x: 50, y: 100 },
                TouchContact { x: 250, y: 100 },
            ]))
            .await;
            proc.on_touch_event(frame(&[])).await;

            // Three-finger swipe right (second swipe within throttle is suppressed).
            proc.on_touch_event(frame(&[
                TouchContact { x: 100, y: 100 },
                TouchContact { x: 150, y: 100 },
                TouchContact { x: 200, y: 100 },
            ]))
            .await;
            proc.on_touch_event(frame(&[
                TouchContact { x: 220, y: 100 },
                TouchContact { x: 270, y: 100 },
                TouchContact { x: 320, y: 100 },
            ]))
            .await;
            proc.on_touch_event(frame(&[
                TouchContact { x: 340, y: 100 },
                TouchContact { x: 390, y: 100 },
                TouchContact { x: 440, y: 100 },
            ]))
            .await;
            proc.on_touch_event(frame(&[])).await;
        });

        let events = drain_keys(&mut key_sub);
        assert_eq!(
            events.iter().filter(|e| **e == (TouchGesture::PinchOut, true)).count(),
            2
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| **e == (TouchGesture::ThreeFingerSwipeRight, true))
                .count(),
            1
        );
    }
}
