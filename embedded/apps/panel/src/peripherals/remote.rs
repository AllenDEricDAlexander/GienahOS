//! NEC remote bindings. Repeats may adjust brightness but cannot repeatedly
//! toggle controls. Learning is explicit and stores the full sender identity.
use crate::inputs::IrFrame;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Key {
    Next,
    Prev,
    Play,
    Up,
    Down,
    Mute,
    Mode(u8),
}
impl Key {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "next" => Self::Next,
            "prev" => Self::Prev,
            "play" => Self::Play,
            "up" => Self::Up,
            "down" => Self::Down,
            "mute" => Self::Mute,
            _ => return None,
        })
    }
    fn index(self) -> usize {
        match self {
            Self::Next => 0,
            Self::Prev => 1,
            Self::Play => 2,
            Self::Up => 3,
            Self::Down => 4,
            Self::Mute => 5,
            Self::Mode(_) => unreachable!(),
        }
    }
}
#[derive(Default)]
pub(super) struct Remote {
    learned: [Option<(IrFrame, Key)>; 6],
    pub learning: Option<Key>,
    pub received: u32,
    pub last: Option<IrFrame>,
}

impl Remote {
    pub fn receive(&mut self, mut frame: IrFrame) -> Option<Key> {
        let repeat = frame.repeat;
        self.received = self.received.wrapping_add(1);
        self.last = Some(frame);
        frame.repeat = false;
        if let Some(key) = self.learning {
            if !repeat {
                for slot in &mut self.learned {
                    if slot.is_some_and(|(f, _)| f == frame) {
                        *slot = None;
                    }
                }
                self.learned[key.index()] = Some((frame, key));
                self.learning = None;
            }
            return None;
        }
        let learned = self.learned.iter().flatten().find(|(f, _)| *f == frame);
        let key = if let Some((_, key)) = learned {
            *key
        } else {
            if frame.address != 0 || frame.extended {
                return None;
            }
            match frame.command {
                0x43 => Key::Next,
                0x44 => Key::Prev,
                0x40 => Key::Play,
                0x46 | 0x09 => Key::Up,
                0x15 | 0x07 => Key::Down,
                0x45 | 0x47 => Key::Mute,
                0x0c => Key::Mode(0),
                0x18 => Key::Mode(1),
                0x5e => Key::Mode(2),
                0x08 => Key::Mode(3),
                0x1c => Key::Mode(4),
                _ => return None,
            }
        };
        (!repeat || matches!(key, Key::Up | Key::Down)).then_some(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn learn_filters_other_senders_and_repeat_toggles() {
        let mut r = Remote::default();
        let mut frame = IrFrame {
            address: 0,
            command: 0x43,
            extended: false,
            repeat: false,
        };
        assert_eq!(r.receive(frame), Some(Key::Next));
        frame.repeat = true;
        assert_eq!(r.receive(frame), None);
        frame.repeat = false;
        frame.address = 0x1234;
        frame.extended = true;
        assert_eq!(r.receive(frame), None);
        r.learning = Some(Key::Up);
        assert_eq!(r.receive(frame), None);
        assert_eq!(r.receive(frame), Some(Key::Up));
        frame.repeat = true;
        assert_eq!(r.receive(frame), Some(Key::Up));
        frame.address = 0x1235;
        assert_eq!(r.receive(frame), None);
    }
}
