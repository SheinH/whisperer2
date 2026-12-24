//! The recording overlay: the MacBook's notch grows two short wings, with the state on the left and
//! a level meter on the right, and opens downward to show the words as they are recognized.
//! Screens without a notch get the same at the top centre.
//!
//! It never takes the focus or a click.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibilityAnnouncementKey, NSAccessibilityAnnouncementRequestedNotification,
    NSAccessibilityPostNotificationWithUserInfo, NSAccessibilityPriorityKey,
    NSAccessibilityPriorityLevel, NSAnimationContext, NSAppearance, NSAppearanceCustomization,
    NSAppearanceNameDarkAqua, NSApplication, NSBackingStoreType, NSColor, NSFont,
    NSFontAttributeName, NSFontWeightMedium, NSFontWeightSemibold, NSForegroundColorAttributeName,
    NSImage, NSImageScaling, NSImageSymbolConfiguration, NSImageView, NSMainMenuWindowLevel,
    NSPanel, NSScreen, NSTextField, NSView, NSWindowAnimationBehavior, NSWindowCollectionBehavior,
    NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::{CFRetained, CGFloat};
use objc2_core_graphics::{CGMutablePath, CGPath};
use objc2_foundation::{
    NSDictionary, NSMutableAttributedString, NSNumber, NSPoint, NSRange, NSRect, NSSize, NSString,
    NSTimer,
};
use objc2_quartz_core::{
    CABasicAnimation, CALayer, CAMediaTiming, CAMediaTimingFunction, CAShapeLayer, CATransaction,
    kCAMediaTimingFunctionEaseInEaseOut,
};
use whisperer_platform::{LevelSource, Phase, View};

/// The concave curve where the island meets the edge of the screen.
const FLARE: CGFloat = 6.0;
/// A wing is as wide as the menu bar is high, plus this.
const WING_EXTRA: CGFloat = 8.0;
/// Between the wings on screens without a notch.
const NO_NOTCH_GAP: CGFloat = 6.0;
/// For screens whose menu bar is hidden.
const FALLBACK_BAR_HEIGHT: CGFloat = 24.0;

const GLYPH: CGFloat = 16.0;
const DOT: CGFloat = 8.0;
const BAR_WEIGHTS: [f64; 4] = [0.6, 1.0, 0.85, 0.55];
const BAR_WIDTH: CGFloat = 2.5;
const BAR_GAP: CGFloat = 2.5;
const BAR_MIN_HEIGHT: CGFloat = 2.5;
const METER_WIDTH: CGFloat = 4.0 * BAR_WIDTH + 3.0 * BAR_GAP;
const METER_INTERVAL: f64 = 1.0 / 30.0;

const TEXT_ISLAND_WIDTH: CGFloat = 460.0;
const TEXT_INSET: CGFloat = 16.0;
const TEXT_TOP: CGFloat = 4.0;
const TEXT_BOTTOM: CGFloat = 12.0;
const TEXT_SIZE: CGFloat = 13.0;
const TEXT_LINES: CGFloat = 3.0;
/// Only the last lines are visible, so there is no point in laying out an entire speech. The
/// start moves in steps, or every new word would wrap all lines differently.
const TEXT_KEEP_CHARS: usize = 400;
const TEXT_STEP_CHARS: usize = 200;

const APPEAR: f64 = 0.45;
const RESIZE: f64 = 0.25;
const DISAPPEAR: f64 = 0.3;

define_class!(
    // SAFETY: NSPanel's designated initializer is used, and there is no Drop.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "WhispererOverlayPanel"]
    #[ivars = ()]
    struct Panel;

    // SAFETY: The signatures are those of the overridden methods.
    impl Panel {
        /// AppKit would move the panel out from under the menu bar.
        #[unsafe(method(constrainFrameRect:toScreen:))]
        fn constrain_frame_rect(&self, frame: NSRect, _: Option<&NSScreen>) -> NSRect {
            let () = self.ivars();
            frame
        }

        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            false
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            false
        }
    }
);

pub struct Overlay(Rc<Inner>);

struct Inner {
    panel: Retained<Panel>,
    island: Retained<CAShapeLayer>,
    /// Left wing.
    status: Retained<NSView>,
    dot: Retained<CALayer>,
    icon: Retained<NSImageView>,
    /// Right wing.
    meter: Retained<NSView>,
    bars: Vec<Retained<CALayer>>,
    /// Shows the bottom lines of the label.
    text_window: Retained<NSView>,
    label: Retained<NSTextField>,
    line_height: CGFloat,

    level: LevelSource,
    geometry: Cell<Geometry>,
    shown: Cell<Phase>,
    text_height: Cell<CGFloat>,
    /// Counts state changes, so that the end of an outdated animation does nothing.
    generation: Cell<u64>,
    meter_timer: RefCell<Option<Retained<NSTimer>>>,
    linger_timer: RefCell<Option<Retained<NSTimer>>>,
    mtm: MainThreadMarker,
}

/// Depends on the screen, so it is measured each time the overlay appears.
#[derive(Clone, Copy)]
struct Geometry {
    has_notch: bool,
    bar_height: CGFloat,
    /// The notch, or the stand-in for it.
    gap: CGFloat,
    wing: CGFloat,
    radius: CGFloat,
    meter_height: CGFloat,
}

impl Geometry {
    fn new(has_notch: bool, bar_height: CGFloat, gap: CGFloat) -> Self {
        Self {
            has_notch,
            bar_height,
            gap,
            wing: (bar_height + WING_EXTRA).round(),
            radius: (bar_height * 0.32).min(11.0).round(),
            meter_height: (bar_height * 0.4).clamp(9.0, 14.0).round(),
        }
    }

    fn compact_width(&self) -> CGFloat {
        self.gap + 2.0 * self.wing
    }
}

impl Overlay {
    pub fn new(level: LevelSource, mtm: MainThreadMarker) -> Self {
        Self(Rc::new(Inner::new(level, mtm)))
    }

    pub fn render(&self, view: &View) {
        let phase = if view.overlay { view.phase } else { Phase::Idle };
        self.0.render(phase, view);
    }
}

impl Inner {
    fn new(level: LevelSource, mtm: MainThreadMarker) -> Self {
        let panel = Panel::alloc(mtm).set_ivars(());
        // SAFETY: The signature is that of NSPanel's designated initializer.
        let panel: Retained<Panel> = unsafe {
            msg_send![super(panel),
                initWithContentRect: rect(0.0, 0.0, 200.0, 100.0),
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: true]
        };
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(false);
        panel.setIgnoresMouseEvents(true);
        panel.setHidesOnDeactivate(false);
        panel.setFloatingPanel(true);
        // After setFloatingPanel, which resets it. Above the menu bar.
        panel.setLevel(NSMainMenuWindowLevel + 3);
        // SAFETY: The panel is kept by us, not by itself.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        // The island is always black, so what is on it is always light.
        // SAFETY: The constant is valid wherever AppKit is.
        panel.setAppearance(
            NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua }).as_deref(),
        );

        let root = NSView::new(mtm);
        root.setWantsLayer(true);
        panel.setContentView(Some(&root));

        let island = CAShapeLayer::new();
        island.setFillColor(Some(&NSColor::blackColor().CGColor()));
        if let Some(layer) = root.layer() {
            layer.addSublayer(&island);
        }

        let status = layer_view(rect(0.0, 0.0, GLYPH, GLYPH), mtm);
        let dot = CALayer::new();
        dot.setBackgroundColor(Some(&NSColor::systemRedColor().CGColor()));
        dot.setCornerRadius(DOT / 2.0);
        dot.setFrame(rect((GLYPH - DOT) / 2.0, (GLYPH - DOT) / 2.0, DOT, DOT));
        if let Some(layer) = status.layer() {
            layer.addSublayer(&dot);
        }
        let icon = NSImageView::new(mtm);
        icon.setFrame(rect(0.0, 0.0, GLYPH, GLYPH));
        icon.setImageScaling(NSImageScaling::ScaleNone);
        icon.setContentTintColor(Some(&NSColor::colorWithWhite_alpha(1.0, 0.9)));
        icon.setWantsLayer(true);
        status.addSubview(&icon);
        root.addSubview(&status);

        let meter = layer_view(rect(0.0, 0.0, METER_WIDTH, GLYPH), mtm);
        let bars = (0..BAR_WEIGHTS.len())
            .map(|index| {
                let bar = CALayer::new();
                bar.setBackgroundColor(Some(&NSColor::colorWithWhite_alpha(1.0, 0.85).CGColor()));
                bar.setCornerRadius(BAR_WIDTH / 2.0);
                bar.setBounds(rect(0.0, 0.0, BAR_WIDTH, BAR_MIN_HEIGHT));
                let x = index as CGFloat * (BAR_WIDTH + BAR_GAP) + BAR_WIDTH / 2.0;
                bar.setPosition(NSPoint::new(x, GLYPH / 2.0));
                if let Some(layer) = meter.layer() {
                    layer.addSublayer(&bar);
                }
                bar
            })
            .collect();
        root.addSubview(&meter);

        let text_window = layer_view(NSRect::ZERO, mtm);
        text_window.setClipsToBounds(true);
        let label = NSTextField::wrappingLabelWithString(&NSString::from_str("X"), mtm);
        label.setSelectable(false);
        // SAFETY: The constant is valid wherever AppKit is.
        let font = NSFont::systemFontOfSize_weight(TEXT_SIZE, unsafe { NSFontWeightMedium });
        label.setFont(Some(&font));
        text_window.addSubview(&label);
        root.addSubview(&text_window);
        let line_height = text_height(&label);

        Self {
            panel,
            island,
            status,
            dot,
            icon,
            meter,
            bars,
            text_window,
            label,
            line_height,
            level,
            geometry: Cell::new(Geometry::new(false, FALLBACK_BAR_HEIGHT, NO_NOTCH_GAP)),
            shown: Cell::new(Phase::Idle),
            text_height: Cell::new(0.0),
            generation: Cell::new(0),
            meter_timer: RefCell::new(None),
            linger_timer: RefCell::new(None),
            mtm,
        }
    }

    fn render(self: &Rc<Self>, phase: Phase, view: &View) {
        let changed = self.shown.replace(phase) != phase;
        if !changed && matches!(phase, Phase::Idle | Phase::Done | Phase::Copied | Phase::Failed) {
            return;
        }
        let was_visible = self.panel.isVisible();
        if !was_visible && phase != Phase::Idle {
            self.place();
        }
        self.set_text(phase, view);
        if changed {
            self.stop_timer(&self.linger_timer);
            self.announce(phase, view);
            self.set_status(phase);
            self.set_metering(phase == Phase::Listening);
            let linger = match phase {
                Phase::Done => Some(0.9),
                Phase::Copied => Some(2.5),
                Phase::Failed => Some(3.5),
                _ => None,
            };
            if let Some(seconds) = linger {
                let timer = self.timer(seconds, false, |inner| {
                    inner.shown.set(Phase::Idle);
                    inner.disappear();
                });
                self.linger_timer.replace(Some(timer));
            }
        }
        match (phase, was_visible) {
            (Phase::Idle, _) => self.disappear(),
            (_, false) => self.appear(),
            (_, true) => {
                // Also brings it back if it was about to go.
                self.generation.set(self.generation.get() + 1);
                self.lay_out(true, RESIZE, None);
            }
        }
    }

    /// Puts the panel at the top of the screen that has the focus.
    fn place(&self) {
        let screens = NSScreen::screens(self.mtm);
        let Some(screen) = NSScreen::mainScreen(self.mtm).or_else(|| screens.firstObject()) else {
            return;
        };
        let frame = screen.frame();
        let (left, right) = (screen.auxiliaryTopLeftArea(), screen.auxiliaryTopRightArea());
        let notch_height = screen.safeAreaInsets().top;
        let (geometry, center) =
            if notch_height > 0.0 && left.size.width > 0.0 && right.size.width > 0.0 {
                let gap = frame.size.width - left.size.width - right.size.width;
                (Geometry::new(true, notch_height, gap), left.size.width + gap / 2.0)
            } else {
                let visible = screen.visibleFrame();
                let bar = top(frame) - top(visible);
                let bar = if bar > 4.0 { bar } else { FALLBACK_BAR_HEIGHT };
                (Geometry::new(false, bar, NO_NOTCH_GAP), frame.size.width / 2.0)
            };
        self.geometry.set(geometry);

        // Large enough for every state. The unused part is transparent and lets clicks through.
        let width = geometry.compact_width().max(TEXT_ISLAND_WIDTH) + 2.0 * FLARE;
        let height = geometry.bar_height + TEXT_TOP + TEXT_LINES * self.line_height + TEXT_BOTTOM;
        let x = frame.origin.x + (center - width / 2.0).round();
        self.panel.setFrame_display(rect(x, top(frame) - height, width, height), false);
    }

    fn set_text(&self, phase: Phase, view: &View) {
        let copied = "Copied. Press ⌘V to paste it where you want it.";
        let (solid, faint) = match phase {
            Phase::Listening | Phase::Transcribing if view.overlay_transcript => {
                (view.finalized.as_str(), view.provisional.as_str())
            }
            Phase::Copied => (copied, ""),
            Phase::Failed => (view.last_error.as_deref().unwrap_or("Something went wrong"), ""),
            _ => ("", ""),
        };
        let text = format!("{solid}{faint}");
        let start = tail_start(&text);
        let text = text[start..].trim_start();
        if text.is_empty() {
            self.text_height.set(0.0);
            return;
        }

        let string = NSMutableAttributedString::from_nsstring(&NSString::from_str(text));
        let length = string.length();
        let faint_length = faint.encode_utf16().count().min(length);
        let solid_range = NSRange::new(0, length - faint_length);
        let faint_range = NSRange::new(length - faint_length, faint_length);
        // SAFETY: The attributes have values of the documented types, and the ranges are inside.
        unsafe {
            if let Some(font) = self.label.font() {
                string.addAttribute_value_range(
                    NSFontAttributeName,
                    &font,
                    NSRange::new(0, length),
                );
            }
            for (alpha, range) in [(0.95, solid_range), (0.5, faint_range)] {
                let color = NSColor::colorWithWhite_alpha(1.0, alpha);
                string.addAttribute_value_range(NSForegroundColorAttributeName, &color, range);
            }
        }
        self.label.setAttributedStringValue(&string);

        let full = text_height(&self.label);
        let shown = full.min((TEXT_LINES * self.line_height).round());
        self.label.setFrame(rect(0.0, 0.0, text_width(), full));
        self.text_height.set(shown);
    }

    fn appear(&self) {
        self.generation.set(self.generation.get() + 1);
        // Grows out of the notch, where it can't be seen: black on black.
        self.lay_out(false, 0.0, None);
        self.panel.orderFrontRegardless();
        self.lay_out(true, APPEAR, None);
    }

    fn disappear(self: &Rc<Self>) {
        if !self.panel.isVisible() {
            return;
        }
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.text_height.set(0.0);
        let inner = Rc::downgrade(self);
        self.lay_out(
            false,
            DISAPPEAR,
            Some(Box::new(move || {
                if let Some(inner) = inner.upgrade()
                    && inner.generation.get() == generation
                {
                    inner.panel.orderOut(None);
                    // Nothing keeps running while it is hidden.
                    inner.dot.removeAllAnimations();
                    if let Some(layer) = inner.icon.layer() {
                        layer.removeAllAnimations();
                    }
                }
            })),
        );
    }

    fn lay_out(&self, visible: bool, duration: f64, done: Option<Box<dyn Fn()>>) {
        let duration = if reduce_motion() { 0.0 } else { duration };
        let geometry = self.geometry.get();
        let panel = self.panel.frame().size;
        let center = panel.width / 2.0;
        let text_height = self.text_height.get();
        let has_text = visible && text_height > 0.0;

        let width = match (visible, has_text) {
            (true, true) => geometry.compact_width().max(TEXT_ISLAND_WIDTH),
            (true, false) => geometry.compact_width(),
            (false, _) if geometry.has_notch => geometry.gap,
            (false, _) => 2.0 * geometry.radius,
        };
        let text_space = if has_text { TEXT_TOP + text_height + TEXT_BOTTOM } else { 0.0 };
        let bottom = panel.height - geometry.bar_height - text_space;
        let radius = if has_text { 16.0 } else { geometry.radius };
        let path = island_path(center, panel.height, bottom, width, radius);

        // The contents tuck in towards the centre as the wings retract.
        let middle = panel.height - geometry.bar_height / 2.0;
        let offset = geometry.gap / 2.0 + if visible { geometry.wing / 2.0 } else { 0.0 };
        let wing_frame = |x: CGFloat, width: CGFloat| {
            rect((x - width / 2.0).round(), (middle - GLYPH / 2.0).round(), width, GLYPH)
        };
        let status_frame = wing_frame(center - offset, GLYPH);
        let meter_frame = wing_frame(center + offset, METER_WIDTH);
        let text_frame = rect(
            (center - text_width() / 2.0).round(),
            bottom + TEXT_BOTTOM,
            text_width(),
            text_height,
        );
        // Fast at first, settling gently.
        let timing = CAMediaTimingFunction::functionWithControlPoints(0.2, 0.9, 0.25, 1.0);
        let opacity = if visible || geometry.has_notch { 1.0 } else { 0.0 };

        CATransaction::begin();
        CATransaction::setDisableActions(true);
        if duration > 0.0 {
            // SAFETY: Only read, and dropped right away.
            let presentation = unsafe { self.island.presentationLayer() };
            let presentation = presentation.and_then(|layer| layer.downcast::<CAShapeLayer>().ok());
            let from = presentation.and_then(|layer| layer.path()).or(self.island.path());
            // SAFETY: The values have the types of the animated properties.
            unsafe {
                let grow =
                    CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("path")));
                grow.setFromValue(from.as_deref().map(|path| path.as_ref()));
                grow.setDuration(duration);
                grow.setTimingFunction(Some(&timing));
                self.island.addAnimation_forKey(&grow, Some(&NSString::from_str("path")));
            }
        }
        self.island.setPath(Some(&path));
        self.island.setOpacity(opacity);
        CATransaction::commit();

        let metering = self.shown.get() == Phase::Listening;
        let changes = RcBlock::new(move |context: std::ptr::NonNull<NSAnimationContext>| {
            // SAFETY: AppKit passes the current context.
            let context = unsafe { context.as_ref() };
            context.setDuration(duration);
            context.setTimingFunction(Some(&timing));
            context.setAllowsImplicitAnimation(true);
            for (view, frame, shown) in [
                (&self.status, status_frame, visible),
                (&self.meter, meter_frame, visible && metering),
                (&self.text_window, text_frame, has_text),
            ] {
                view.setFrame(frame);
                view.setAlphaValue(if shown { 1.0 } else { 0.0 });
            }
        });
        let done = done.map(RcBlock::new);
        NSAnimationContext::runAnimationGroup_completionHandler(&changes, done.as_deref());
    }

    fn set_status(&self, phase: Phase) {
        let symbol = match phase {
            // Red only while the microphone is live.
            Phase::Idle | Phase::Listening => None,
            Phase::Opening => Some("mic"),
            Phase::Transcribing => Some("ellipsis"),
            Phase::Done => Some("checkmark"),
            Phase::Copied => Some("doc.on.clipboard"),
            Phase::Failed => Some("exclamationmark"),
        };
        if phase == Phase::Idle {
            return; // keeps what it shows while it disappears
        }
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.dot.setHidden(symbol.is_some());
        CATransaction::commit();
        self.icon.setHidden(symbol.is_none());
        self.dot.removeAllAnimations();
        if let Some(layer) = self.icon.layer() {
            layer.removeAllAnimations();
        }
        if let Some(symbol) = symbol {
            self.icon.setImage(symbol_image(symbol).as_deref());
        }
        match phase {
            Phase::Listening => pulse(&self.dot, 1.0),
            Phase::Transcribing => {
                if let Some(layer) = self.icon.layer() {
                    pulse(&layer, 0.5);
                }
            }
            _ => {}
        }
    }

    fn set_metering(self: &Rc<Self>, on: bool) {
        self.stop_timer(&self.meter_timer);
        self.set_level(0.0);
        if on {
            let timer = self.timer(METER_INTERVAL, true, |inner| {
                inner.set_level(f64::from((inner.level)()));
            });
            self.meter_timer.replace(Some(timer));
        }
    }

    fn set_level(&self, level: f64) {
        let range = self.geometry.get().meter_height - BAR_MIN_HEIGHT;
        CATransaction::begin();
        CATransaction::setAnimationDuration(0.09);
        for (bar, weight) in self.bars.iter().zip(BAR_WEIGHTS) {
            let height = BAR_MIN_HEIGHT + range * (level * weight).clamp(0.0, 1.0);
            bar.setBounds(rect(0.0, 0.0, BAR_WIDTH, height));
        }
        CATransaction::commit();
    }

    /// VoiceOver users get the same information.
    fn announce(&self, phase: Phase, view: &View) {
        let text = match phase {
            Phase::Listening => "Listening",
            Phase::Transcribing => "Transcribing",
            Phase::Done => "Done",
            Phase::Copied => "Copied to the clipboard",
            Phase::Failed => view.last_error.as_deref().unwrap_or("Transcription failed"),
            Phase::Idle | Phase::Opening => return,
        };
        let text = NSString::from_str(text);
        let priority = NSNumber::numberWithInteger(NSAccessibilityPriorityLevel::High.0);
        // SAFETY: The dictionary has the documented keys and values.
        unsafe {
            let info = NSDictionary::from_slices(
                &[NSAccessibilityAnnouncementKey, NSAccessibilityPriorityKey],
                &[text.as_ref(), priority.as_ref()],
            );
            NSAccessibilityPostNotificationWithUserInfo(
                &NSApplication::sharedApplication(self.mtm),
                NSAccessibilityAnnouncementRequestedNotification,
                Some(&info),
            );
        }
    }

    fn timer(
        self: &Rc<Self>,
        seconds: f64,
        repeats: bool,
        action: impl Fn(&Rc<Self>) + 'static,
    ) -> Retained<NSTimer> {
        let inner: Weak<Self> = Rc::downgrade(self);
        let block = RcBlock::new(move |_| {
            if let Some(inner) = inner.upgrade() {
                action(&inner);
            }
        });
        // SAFETY: Scheduled and run on the main thread, where everything the block uses lives.
        unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(seconds, repeats, &block) }
    }

    fn stop_timer(&self, slot: &RefCell<Option<Retained<NSTimer>>>) {
        if let Some(timer) = slot.take() {
            timer.invalidate();
        }
    }
}

/// Black, flush with the top edge, with flares into it and rounded corners at the bottom. Always
/// made of the same elements, so that one shape can turn into another.
fn island_path(
    center: CGFloat,
    top: CGFloat,
    bottom: CGFloat,
    width: CGFloat,
    radius: CGFloat,
) -> CFRetained<CGPath> {
    let (left, right) = (center - width / 2.0, center + width / 2.0);
    let radius = radius.min(width / 2.0);
    let path = CGMutablePath::new();
    let none = std::ptr::null();
    // SAFETY: A null transform means none.
    unsafe {
        CGMutablePath::move_to_point(Some(&path), none, left - FLARE, top);
        CGMutablePath::add_quad_curve_to_point(Some(&path), none, left, top, left, top - FLARE);
        CGMutablePath::add_line_to_point(Some(&path), none, left, bottom + radius);
        CGMutablePath::add_quad_curve_to_point(
            Some(&path),
            none,
            left,
            bottom,
            left + radius,
            bottom,
        );
        CGMutablePath::add_line_to_point(Some(&path), none, right - radius, bottom);
        CGMutablePath::add_quad_curve_to_point(
            Some(&path),
            none,
            right,
            bottom,
            right,
            bottom + radius,
        );
        CGMutablePath::add_line_to_point(Some(&path), none, right, top - FLARE);
        CGMutablePath::add_quad_curve_to_point(Some(&path), none, right, top, right + FLARE, top);
    }
    CGMutablePath::close_subpath(Some(&path));
    // SAFETY: A mutable path is a path.
    unsafe { CFRetained::cast_unchecked(path) }
}

/// Where the part of the text that is worth laying out begins.
fn tail_start(text: &str) -> usize {
    let length = text.chars().count();
    let skip = length.saturating_sub(TEXT_KEEP_CHARS).div_ceil(TEXT_STEP_CHARS) * TEXT_STEP_CHARS;
    if skip == 0 || skip >= length {
        return 0;
    }
    let start = text.char_indices().nth(skip).map_or(0, |(index, _)| index);
    // At a word, if there is one.
    text[start..].find(' ').map_or(start, |space| start + space)
}

fn text_width() -> CGFloat {
    TEXT_ISLAND_WIDTH - 2.0 * TEXT_INSET
}

fn text_height(label: &NSTextField) -> CGFloat {
    let bounds = rect(0.0, 0.0, text_width(), 10_000.0);
    label.cell().map_or(0.0, |cell| cell.cellSizeForBounds(bounds).height.ceil())
}

fn symbol_image(name: &str) -> Option<Retained<NSImage>> {
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        None,
    )?;
    // SAFETY: The constant is valid wherever AppKit is.
    let weight = unsafe { NSFontWeightSemibold };
    let configuration = NSImageSymbolConfiguration::configurationWithPointSize_weight(12.0, weight);
    image.imageWithSymbolConfiguration(&configuration)
}

fn pulse(layer: &CALayer, seconds: f64) {
    if reduce_motion() {
        return;
    }
    // SAFETY: Opacity is a number.
    unsafe {
        let pulse = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("opacity")));
        pulse.setFromValue(Some(&NSNumber::numberWithDouble(1.0)));
        pulse.setToValue(Some(&NSNumber::numberWithDouble(0.4)));
        pulse.setDuration(seconds);
        pulse.setAutoreverses(true);
        pulse.setRepeatCount(f32::INFINITY);
        let easing = CAMediaTimingFunction::functionWithName(kCAMediaTimingFunctionEaseInEaseOut);
        pulse.setTimingFunction(Some(&easing));
        layer.addAnimation_forKey(&pulse, Some(&NSString::from_str("pulse")));
    }
}

fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

fn layer_view(frame: NSRect, mtm: MainThreadMarker) -> Retained<NSView> {
    let view = NSView::initWithFrame(NSView::alloc(mtm), frame);
    view.setWantsLayer(true);
    view
}

fn rect(x: CGFloat, y: CGFloat, width: CGFloat, height: CGFloat) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn top(rect: NSRect) -> CGFloat {
    rect.origin.y + rect.size.height
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_loses_its_beginning_in_steps() {
        let text = "word ".repeat(300);
        assert_eq!(tail_start(&text[..400]), 0);
        let starts: std::collections::BTreeSet<_> =
            (401..=600).map(|length| tail_start(&text[..length])).collect();
        assert_eq!(starts.len(), 1, "the same start for a while");
        for length in 1..text.len() {
            assert!(text[..length].len() - tail_start(&text[..length]) <= TEXT_KEEP_CHARS);
        }
        // Without spaces, and with characters of several bytes.
        let start = tail_start(&"é".repeat(1000));
        assert_eq!(start % 2, 0);
    }
}
