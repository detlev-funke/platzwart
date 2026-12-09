//! Dragging files to other programs under X11: the source's side of the
//! XDND protocol (version 5, <https://freedesktop.org/wiki/Specifications/XDND/>)
//! – which window under the pointer takes drops, and what to tell it as the
//! pointer moves, the keys change, the target answers and the button is let
//! go. Talking to the X server is the Linux backend's (`linux/drag.rs`);
//! everything here is plain data, so it is tested everywhere.

/// The XDND version spoken (the newest); targets older than 3 are left out,
/// as other sources do.
pub(crate) const VERSION: u32 = 5;
const OLDEST: u32 = 3;
/// How deep the windows are searched for one that takes drops.
const DEPTH: usize = 32;

/// A window that takes drops (where the pointer is).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    /// The window that takes them (`XdndAware`).
    pub window: u32,
    /// Where the messages go: the window itself, or the proxy it names
    /// (`XdndProxy`).
    pub to: u32,
    /// The version both sides speak.
    pub version: u32,
}

/// What the source tells the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Message {
    Enter(Target),
    Position { target: Target, x: i16, y: i16, time: u32, action: Action },
    Leave(Target),
    Drop { target: Target, time: u32 },
}

/// What the target is asked to do with the files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Copy,
    Move,
    Link,
}

impl Action {
    /// What the keys held ask for, as file managers read them: Shift
    /// moves, Ctrl + Shift (or Alt) links; otherwise a copy – the target
    /// may still choose otherwise.
    pub(crate) fn from_keys(shift: bool, control: bool, alt: bool) -> Self {
        match (shift, control, alt) {
            (true, true, _) | (_, _, true) => Self::Link,
            (true, false, false) => Self::Move,
            _ => Self::Copy,
        }
    }
}

/// The windows on the screen, as far as a drag needs them.
pub(crate) trait Screen {
    /// The child of `window` that holds the point (`x`, `y` on the root
    /// window), if any.
    fn child_at(&self, window: u32, x: i16, y: i16) -> Option<u32>;
    /// The XDND version `window` takes drops with (`XdndAware`), if any.
    fn aware(&self, window: u32) -> Option<u32>;
    /// The window `window` names as its proxy (`XdndProxy`), if any.
    fn proxy(&self, window: u32) -> Option<u32>;
}

/// The window taking drops at the point: from the root down, the first that
/// says it takes them – on its own or through a proxy that names itself as
/// proxy too (as the spec wants, else the name is stale). `None` where no
/// window does.
pub(crate) fn target_at(screen: &impl Screen, root: u32, x: i16, y: i16) -> Option<Target> {
    let mut window = root;
    for _ in 0..DEPTH {
        window = screen.child_at(window, x, y)?;
        let proxy = screen.proxy(window).filter(|&p| screen.proxy(p) == Some(p));
        let to = proxy.unwrap_or(window);
        if let Some(theirs) = screen.aware(to) {
            return (theirs >= OLDEST).then(|| Target { window, to, version: theirs.min(VERSION) });
        }
    }
    None
}

/// A drag on its way: what was said to which target, and what it answered.
#[derive(Debug, Default)]
pub(crate) struct Drag {
    over: Option<Target>,
    /// A position went out and its answer has not come yet: the next one
    /// waits for it (as the spec wants).
    asked: bool,
    /// The newest position, held back while an answer is out.
    held: Option<(i16, i16, u32, Action)>,
    /// What was sent last – sent again only when something changed.
    sent: Option<(i16, i16, Action)>,
    /// The target's last answer: it takes the drop.
    accepted: bool,
}

impl Drag {
    /// The pointer is at `x`, `y` (on the root window) over `target`
    /// (`None`: over nothing taking drops) with `action` asked for.
    pub(crate) fn pointer(&mut self, target: Option<Target>, x: i16, y: i16, time: u32, action: Action) -> Vec<Message> {
        let mut out = Vec::new();
        if self.over.map(|t| t.window) != target.map(|t| t.window) {
            out.extend(self.over.take().map(Message::Leave));
            *self = Self::default();
            if let Some(target) = target {
                self.over = Some(target);
                out.push(Message::Enter(target));
            }
        }
        if self.over.is_some() && self.sent != Some((x, y, action)) {
            if self.asked {
                self.held = Some((x, y, time, action));
            } else {
                out.extend(self.position(x, y, time, action));
            }
        }
        out
    }

    fn position(&mut self, x: i16, y: i16, time: u32, action: Action) -> Option<Message> {
        let target = self.over?;
        self.asked = true;
        self.sent = Some((x, y, action));
        Some(Message::Position { target, x, y, time, action })
    }

    /// The window `from` answered a position (`XdndStatus`): whether it
    /// takes the drop there. A position held back goes out now.
    pub(crate) fn status(&mut self, from: u32, accepts: bool) -> Vec<Message> {
        if self.over.map(|t| t.window) != Some(from) || !self.asked {
            // From a window left already, or unasked.
            return Vec::new();
        }
        self.asked = false;
        self.accepted = accepts;
        match self.held.take() {
            Some((x, y, time, action)) => self.position(x, y, time, action).into_iter().collect(),
            None => Vec::new(),
        }
    }

    /// Whether an answer is still out.
    pub(crate) fn waiting(&self) -> bool {
        self.asked
    }

    /// The button was let go: dropped where the target takes it (with
    /// `true`), else the target is left.
    pub(crate) fn release(&mut self, time: u32) -> (Option<Message>, bool) {
        let target = self.over.take();
        let accepted = self.accepted && !self.asked;
        *self = Self::default();
        match target {
            Some(target) if accepted => (Some(Message::Drop { target, time }), true),
            Some(target) => (Some(Message::Leave(target)), false),
            None => (None, false),
        }
    }

    /// Esc: the target is left, nothing dropped.
    pub(crate) fn cancel(&mut self) -> Option<Message> {
        let target = self.over.take();
        *self = Self::default();
        target.map(Message::Leave)
    }
}

/// The atoms the messages are made of.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Atoms {
    pub enter: u32,
    pub position: u32,
    pub leave: u32,
    pub drop: u32,
    pub copy: u32,
    pub move_: u32,
    pub link: u32,
}

/// A message as the X client message it is sent as: to which window, with
/// which window named in it, of which type, with which data.
pub(crate) fn encode(message: &Message, source: u32, types: &[u32], atoms: &Atoms) -> (u32, u32, u32, [u32; 5]) {
    match *message {
        Message::Enter(target) => {
            let more = u32::from(types.len() > 3);
            let mut data = [source, (target.version << 24) | more, 0, 0, 0];
            for (slot, &kind) in data[2..].iter_mut().zip(types) {
                *slot = kind;
            }
            (target.to, target.window, atoms.enter, data)
        }
        Message::Position { target, x, y, time, action } => {
            let action = match action {
                Action::Copy => atoms.copy,
                Action::Move => atoms.move_,
                Action::Link => atoms.link,
            };
            // The coordinates as the protocol packs them: x high, y low.
            let at = (u32::from(x as u16) << 16) | u32::from(y as u16);
            (target.to, target.window, atoms.position, [source, 0, at, time, action])
        }
        Message::Leave(target) => (target.to, target.window, atoms.leave, [source, 0, 0, 0, 0]),
        Message::Drop { target, time } => (target.to, target.window, atoms.drop, [source, 0, time, 0, 0]),
    }
}

/// A target's answer to a position (`XdndStatus`): who answers, whether it
/// takes the drop.
pub(crate) fn status(data: [u32; 5]) -> (u32, bool) {
    (data[0], data[1] & 1 != 0)
}

/// A target's word that the drop is done (`XdndFinished`): who, and
/// whether it worked (only version 5 says; before, it counts as done).
pub(crate) fn finished(data: [u32; 5], version: u32) -> (u32, bool) {
    (data[0], version < 5 || data[1] & 1 != 0)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// Left, top, right, bottom on the root window.
    type Rect = (i16, i16, i16, i16);

    /// Windows as rectangles in their parents, with what they say.
    #[derive(Default)]
    struct Fake {
        children: HashMap<u32, Vec<(u32, Rect)>>,
        aware: HashMap<u32, u32>,
        proxy: HashMap<u32, u32>,
    }

    impl Screen for Fake {
        fn child_at(&self, window: u32, x: i16, y: i16) -> Option<u32> {
            // The topmost (last) that holds the point.
            self.children.get(&window)?.iter().rev().find(|(_, (l, t, r, b))| (*l..*r).contains(&x) && (*t..*b).contains(&y)).map(|(w, _)| *w)
        }
        fn aware(&self, window: u32) -> Option<u32> {
            self.aware.get(&window).copied()
        }
        fn proxy(&self, window: u32) -> Option<u32> {
            self.proxy.get(&window).copied()
        }
    }

    /// Root 1 with two frames side by side: 10 (holding the program's window
    /// 11, version 5) and 20 (holding 21, version 4, with 22 on top of it
    /// that takes nothing).
    fn screen() -> Fake {
        let mut fake = Fake::default();
        fake.children.insert(1, vec![(10, (0, 0, 100, 100)), (20, (100, 0, 200, 100))]);
        fake.children.insert(10, vec![(11, (0, 20, 100, 100))]);
        fake.children.insert(20, vec![(21, (100, 20, 200, 100))]);
        fake.children.insert(21, vec![(22, (150, 50, 160, 60))]);
        fake.aware.insert(11, 5);
        fake.aware.insert(21, 4);
        fake
    }

    #[test]
    fn the_window_taking_drops_is_found() {
        let mut fake = screen();
        assert_eq!(target_at(&fake, 1, 50, 50), Some(Target { window: 11, to: 11, version: 5 }));
        // In the frame's title: nothing takes it.
        assert_eq!(target_at(&fake, 1, 50, 10), None);
        // The window that takes nothing lies inside one that does: that one.
        assert_eq!(target_at(&fake, 1, 155, 55), Some(Target { window: 21, to: 21, version: 4 }));
        // Off every window.
        assert_eq!(target_at(&fake, 1, 500, 500), None);
        // A newer version than ours: ours. An older one than 3: left out.
        fake.aware.insert(11, 7);
        assert_eq!(target_at(&fake, 1, 50, 50).map(|t| t.version), Some(5));
        fake.aware.insert(11, 2);
        assert_eq!(target_at(&fake, 1, 50, 50), None);
        // A proxy: messages go there, the window is still named.
        fake.aware.remove(&11);
        fake.aware.insert(99, 5);
        fake.proxy.insert(11, 99);
        fake.proxy.insert(99, 99);
        assert_eq!(target_at(&fake, 1, 50, 50), Some(Target { window: 11, to: 99, version: 5 }));
        // A stale proxy (not naming itself) is not used.
        fake.proxy.remove(&99);
        assert_eq!(target_at(&fake, 1, 50, 50), None);
    }

    fn target(window: u32) -> Target {
        Target { window, to: window, version: 5 }
    }

    fn position(window: u32, x: i16, time: u32, action: Action) -> Message {
        Message::Position { target: target(window), x, y: 0, time, action }
    }

    #[test]
    fn positions_wait_for_answers() {
        let mut drag = Drag::default();
        assert_eq!(drag.pointer(None, 0, 0, 1, Action::Copy), []);
        assert_eq!(drag.pointer(Some(target(11)), 1, 0, 2, Action::Copy), [Message::Enter(target(11)), position(11, 1, 2, Action::Copy)]);
        // Until it answers, the newest position is held back.
        assert_eq!(drag.pointer(Some(target(11)), 2, 0, 3, Action::Copy), []);
        assert_eq!(drag.pointer(Some(target(11)), 3, 0, 4, Action::Move), []);
        assert!(drag.waiting());
        // An answer from somebody else changes nothing.
        assert_eq!(drag.status(12, true), []);
        assert_eq!(drag.status(11, false), [position(11, 3, 4, Action::Move)]);
        assert_eq!(drag.status(11, true), []);
        assert!(!drag.waiting());
        // Nothing new: nothing sent; the action changing is new.
        assert_eq!(drag.pointer(Some(target(11)), 3, 0, 5, Action::Move), []);
        assert_eq!(drag.pointer(Some(target(11)), 3, 0, 6, Action::Copy), [position(11, 3, 6, Action::Copy)]);
        // On to another window: the first one is left.
        assert_eq!(
            drag.pointer(Some(target(21)), 4, 0, 7, Action::Copy),
            [Message::Leave(target(11)), Message::Enter(target(21)), position(21, 4, 7, Action::Copy)]
        );
        // A late answer of the window left counts no more.
        assert_eq!(drag.status(11, true), []);
        assert!(drag.waiting());
        assert_eq!(drag.pointer(None, 900, 0, 8, Action::Copy), [Message::Leave(target(21))]);
        assert!(!drag.waiting());
    }

    #[test]
    fn dropped_only_where_taken() {
        let mut drag = Drag::default();
        drag.pointer(Some(target(11)), 1, 0, 2, Action::Copy);
        drag.status(11, true);
        assert_eq!(drag.release(9), (Some(Message::Drop { target: target(11), time: 9 }), true));
        // The target said no: it is left.
        let mut drag = Drag::default();
        drag.pointer(Some(target(11)), 1, 0, 2, Action::Copy);
        drag.status(11, false);
        assert_eq!(drag.release(9), (Some(Message::Leave(target(11))), false));
        // Taken before, but the answer to the last move is still out: left.
        let mut drag = Drag::default();
        drag.pointer(Some(target(11)), 1, 0, 2, Action::Copy);
        drag.status(11, true);
        drag.pointer(Some(target(11)), 5, 0, 3, Action::Copy);
        assert_eq!(drag.release(9), (Some(Message::Leave(target(11))), false));
        // Over nothing: nothing to say.
        assert_eq!(Drag::default().release(9), (None, false));
        // Esc: left, whatever it said.
        let mut drag = Drag::default();
        drag.pointer(Some(target(11)), 1, 0, 2, Action::Copy);
        drag.status(11, true);
        assert_eq!(drag.cancel(), Some(Message::Leave(target(11))));
        assert_eq!(drag.release(9), (None, false));
    }

    #[test]
    fn keys_and_messages() {
        assert_eq!(Action::from_keys(false, false, false), Action::Copy);
        assert_eq!(Action::from_keys(false, true, false), Action::Copy);
        assert_eq!(Action::from_keys(true, false, false), Action::Move);
        assert_eq!(Action::from_keys(true, true, false), Action::Link);
        assert_eq!(Action::from_keys(false, false, true), Action::Link);

        let atoms = Atoms { enter: 100, position: 101, leave: 102, drop: 103, copy: 200, move_: 201, link: 202 };
        let proxied = Target { window: 11, to: 99, version: 4 };
        assert_eq!(encode(&Message::Enter(proxied), 7, &[50, 51], &atoms), (99, 11, 100, [7, 4 << 24, 50, 51, 0]));
        assert_eq!(encode(&Message::Enter(proxied), 7, &[50, 51, 52, 53], &atoms), (99, 11, 100, [7, (4 << 24) | 1, 50, 51, 52]));
        let at = Message::Position { target: proxied, x: 300, y: -2, time: 1234, action: Action::Move };
        assert_eq!(encode(&at, 7, &[], &atoms), (99, 11, 101, [7, 0, (300 << 16) | 0xFFFE, 1234, 201]));
        assert_eq!(encode(&Message::Leave(proxied), 7, &[], &atoms), (99, 11, 102, [7, 0, 0, 0, 0]));
        assert_eq!(encode(&Message::Drop { target: proxied, time: 55 }, 7, &[], &atoms), (99, 11, 103, [7, 0, 55, 0, 0]));

        assert_eq!(status([11, 3, 0, 0, 200]), (11, true));
        assert_eq!(status([11, 2, 0, 0, 0]), (11, false));
        assert_eq!(finished([11, 0, 0, 0, 0], 5), (11, false));
        assert_eq!(finished([11, 1, 0, 0, 200], 5), (11, true));
        assert_eq!(finished([11, 0, 0, 0, 0], 4), (11, true));
    }
}
