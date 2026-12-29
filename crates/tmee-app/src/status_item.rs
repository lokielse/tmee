//! The menu bar item (native `NSStatusItem`; gpui has no status item API).
//!
//! Idle: the `waveform` SF Symbol as a template image. Recording: a red dot and the time.
//! Paused: `pause.fill` and the time. The time uses monospaced digits so the item does not change
//! width every second.

use std::time::Duration;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSCellImagePosition, NSColor, NSFont, NSFontAttributeName, NSFontWeightRegular, NSForegroundColorAttributeName, NSImage, NSMenu,
    NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{NSAttributedString, NSDictionary, NSMutableAttributedString, NSString};
use tmee_app::app_state::format_elapsed;
use tmee_app::l10n::tr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Idle,
    Recording(Duration),
    Paused(Duration),
    /// Quitting: waiting for the last recording to be finalized.
    Finishing,
}

pub struct StatusItem {
    item: Retained<NSStatusItem>,
    mtm: MainThreadMarker,
    /// What is drawn now, to skip redundant updates (the UI ticks several times per second).
    shown: Option<(Look, u64)>,
}

fn symbol(name: &str, description: &str) -> Option<Retained<NSImage>> {
    let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), Some(&NSString::from_str(description)))?;
    img.setTemplate(true);
    Some(img)
}

fn run(text: &str, font: &NSFont, color: &NSColor) -> Retained<NSAttributedString> {
    let keys: [&NSString; 2] = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    let values: [&AnyObject; 2] = [font.as_ref(), color.as_ref()];
    let attrs = NSDictionary::from_slices(&keys, &values);
    // SAFETY: the dictionary holds valid attribute values for its keys.
    unsafe { NSAttributedString::new_with_attributes(&NSString::from_str(text), &attrs) }
}

impl StatusItem {
    pub fn new(mtm: MainThreadMarker, menu: &NSMenu) -> StatusItem {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        item.setMenu(Some(menu));
        let mut s = StatusItem { item, mtm, shown: None };
        s.show(Look::Idle);
        s
    }

    pub fn show(&mut self, look: Look) {
        // Redraw only when the visible text changes (whole seconds).
        let secs = match look {
            Look::Recording(d) | Look::Paused(d) => d.as_secs(),
            _ => 0,
        };
        let key = (match look {
            Look::Recording(_) => Look::Recording(Duration::ZERO),
            Look::Paused(_) => Look::Paused(Duration::ZERO),
            other => other,
        }, secs);
        if self.shown == Some(key) {
            return;
        }
        self.shown = Some(key);
        let Some(button) = self.item.button(self.mtm) else { return };

        let size = NSFont::menuBarFontOfSize(0.0).pointSize();
        // SAFETY: reading an AppKit constant.
        let digits = NSFont::monospacedDigitSystemFontOfSize_weight(size, unsafe { NSFontWeightRegular });
        let label = NSColor::labelColor();
        let title = NSMutableAttributedString::new();
        let (image, tooltip) = match look {
            Look::Idle => (symbol("waveform", "Tmee"), "Tmee".to_owned()),
            Look::Recording(d) => {
                let dot = NSFont::systemFontOfSize(size * 0.75);
                title.appendAttributedString(&run("●", &dot, &NSColor::systemRedColor()));
                title.appendAttributedString(&run(&format!("\u{2009}{}", format_elapsed(d)), &digits, &label));
                (None, trf!("Tmee: recording, {time}", time = format_elapsed(d)))
            }
            Look::Paused(d) => {
                title.appendAttributedString(&run(&format!("\u{2009}{}", format_elapsed(d)), &digits, &label));
                (symbol("pause.fill", tr("Paused")), trf!("Tmee: paused at {time}", time = format_elapsed(d)))
            }
            Look::Finishing => {
                title.appendAttributedString(&run(tr("Finishing recording…"), &NSFont::menuBarFontOfSize(0.0), &label));
                (None, tr("Tmee is saving the recording and will quit when it is done").to_owned())
            }
        };
        button.setImage(image.as_deref());
        button.setImagePosition(match (&image, look) {
            (None, _) => NSCellImagePosition::NoImage,
            (Some(_), Look::Idle) => NSCellImagePosition::ImageOnly,
            (Some(_), _) => NSCellImagePosition::ImageLeft,
        });
        button.setAttributedTitle(&title);
        button.setToolTip(Some(&NSString::from_str(&tooltip)));
    }
}
