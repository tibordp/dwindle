//! Icons, from the icon font, and the things that show one. The font holds only
//! the icons listed in scripts/icons.sh.

use std::any::Any;

use crate::geom::{Point, Rect};
use crate::surface::{Grey, Painter};
use crate::text::{FontClass, Fonts, Span, TextLayout, TextStyle};
use crate::theme;
use crate::widget::{Constraints, Event, EventCx, LayoutCx, PaintCx, Size, Status, Tree, Widget, for_me};
use crate::widgets::controls::{Press, colours};
use crate::widgets::icon_glyphs as glyphs;

/// A chess piece, as [`Icon::Chess`] draws it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChessPiece {
    King,
    Queen,
    Rook,
    Bishop,
    Knight,
    Pawn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Home,
    /// Radio waves, all of them if connected. Off, they're struck through.
    Wifi { on: bool, connected: bool },
    Gear,
    Power,
    Back,
    /// A pen stroke this wide, drawn at that width.
    Pen(i32),
    Eraser,
    Trash,
    /// A heartbeat's trace.
    Pulse,
    /// Four small squares.
    Squares,
    Pencil,
    Sun,
    Moon,
    /// A padlock: the screen's locked.
    Lock,
    Clock,
    World,
    Server,
    /// A prompt in a window.
    Terminal,
    /// Three dots: more actions.
    More,
    /// A tick: the chosen item.
    Check,
    Tablet,
    Mouse,
    Folder,
    FolderPlus,
    File,
    Clipboard,
    Eye,
    Printer,
    ScreenShare,
    Tag,
    Battery,
    Usb,
    Info,
    Key,
    Forward,
    Calculator,
    Calendar,
    Notes,
    QrCode,
    Gamepad,
    Snail,
    Bomb,
    Flag,
    Grid3x3,
    SquareTwo,
    Undo,
    Users,
    Robot,
    Network,
    /// A chess piece, filled for black.
    Chess { piece: ChessPiece, filled: bool },
    Divide,
    Times,
    Minus,
    Plus,
    Equals,
    Backspace,
    Play,
    Pause,
    SkipBack,
    SkipForward,
    Music,
    Volume,
    Bluetooth,
    /// Playing in a random order.
    Shuffle,
    /// Playing the list again from the top at its end.
    Repeat,
    /// Playing the one track again.
    RepeatOne,
    Playlist,
    /// Adding to a playlist.
    PlaylistAdd,
    /// An album.
    Disc,
    /// An artist.
    Microphone,
    /// What's to play next.
    Queue,
    Restart,
    Search,
    Cloud,
    /// Sun or moon behind some cloud.
    PartlyCloudy { day: bool },
    Fog,
    Rain,
    Snow,
    Storm,
    Droplet,
    Wind,
    Sunrise,
    Sunset,
}

/// Pixels per em, about three quarters of which the icons fill: on a button, and
/// in a row of a list.
const BUTTON_SIZE: f32 = 72.0;
pub(super) const ROW_SIZE: f32 = 60.0;

impl Icon {
    fn glyph(self) -> Option<char> {
        Some(match self {
            Icon::Home => glyphs::HOME,
            Icon::Wifi { on: false, .. } => glyphs::WIFI_OFF,
            Icon::Wifi { connected: true, .. } => glyphs::WIFI,
            Icon::Wifi { .. } => glyphs::WIFI_1,
            Icon::Gear => glyphs::SETTINGS,
            Icon::Power => glyphs::POWER,
            Icon::Back => glyphs::CHEVRON_LEFT,
            Icon::Pen(_) => return None,
            Icon::Eraser => glyphs::ERASER,
            Icon::Trash => glyphs::TRASH,
            Icon::Pulse => glyphs::ACTIVITY,
            Icon::Squares => glyphs::LAYOUT_GRID,
            Icon::Pencil => glyphs::PENCIL,
            Icon::Sun => glyphs::SUN,
            Icon::Moon => glyphs::MOON,
            Icon::Lock => glyphs::LOCK,
            Icon::Clock => glyphs::CLOCK,
            Icon::World => glyphs::WORLD,
            Icon::Server => glyphs::SERVER,
            Icon::Terminal => glyphs::TERMINAL_2,
            Icon::More => glyphs::DOTS,
            Icon::Check => glyphs::CHECK,
            Icon::Tablet => glyphs::DEVICE_TABLET,
            Icon::Mouse => glyphs::MOUSE,
            Icon::Folder => glyphs::FOLDER,
            Icon::FolderPlus => glyphs::FOLDER_PLUS,
            Icon::File => glyphs::FILE,
            Icon::Clipboard => glyphs::CLIPBOARD,
            Icon::Eye => glyphs::EYE,
            Icon::Printer => glyphs::PRINTER,
            Icon::ScreenShare => glyphs::SCREEN_SHARE,
            Icon::Tag => glyphs::TAG,
            Icon::Battery => glyphs::BATTERY_2,
            Icon::Usb => glyphs::USB,
            Icon::Info => glyphs::INFO_CIRCLE,
            Icon::Key => glyphs::KEY,
            Icon::Forward => glyphs::CHEVRON_RIGHT,
            Icon::Calculator => glyphs::CALCULATOR,
            Icon::Calendar => glyphs::CALENDAR,
            Icon::Notes => glyphs::NOTES,
            Icon::QrCode => glyphs::QRCODE,
            Icon::Gamepad => glyphs::DEVICE_GAMEPAD_2,
            Icon::Snail => glyphs::SNAIL,
            Icon::Bomb => glyphs::BOMB,
            Icon::Flag => glyphs::FLAG,
            Icon::Grid3x3 => glyphs::GRID_3X3,
            Icon::SquareTwo => glyphs::SQUARE_NUMBER_2,
            Icon::Undo => glyphs::ARROW_BACK_UP,
            Icon::Users => glyphs::USERS,
            Icon::Robot => glyphs::ROBOT,
            Icon::Network => glyphs::NETWORK,
            Icon::Chess { piece, filled: false } => match piece {
                ChessPiece::King => glyphs::CHESS_KING,
                ChessPiece::Queen => glyphs::CHESS_QUEEN,
                ChessPiece::Rook => glyphs::CHESS_ROOK,
                ChessPiece::Bishop => glyphs::CHESS_BISHOP,
                ChessPiece::Knight => glyphs::CHESS_KNIGHT,
                ChessPiece::Pawn => glyphs::CHESS,
            },
            Icon::Chess { piece, filled: true } => match piece {
                ChessPiece::King => glyphs::CHESS_KING_FILLED,
                ChessPiece::Queen => glyphs::CHESS_QUEEN_FILLED,
                ChessPiece::Rook => glyphs::CHESS_ROOK_FILLED,
                ChessPiece::Bishop => glyphs::CHESS_BISHOP_FILLED,
                ChessPiece::Knight => glyphs::CHESS_KNIGHT_FILLED,
                ChessPiece::Pawn => glyphs::CHESS_FILLED,
            },
            Icon::Divide => glyphs::DIVIDE,
            Icon::Times => glyphs::X,
            Icon::Minus => glyphs::MINUS,
            Icon::Plus => glyphs::PLUS,
            Icon::Equals => glyphs::EQUAL,
            Icon::Backspace => glyphs::BACKSPACE,
            Icon::Play => glyphs::PLAYER_PLAY,
            Icon::Pause => glyphs::PLAYER_PAUSE,
            Icon::SkipBack => glyphs::PLAYER_SKIP_BACK,
            Icon::SkipForward => glyphs::PLAYER_SKIP_FORWARD,
            Icon::Music => glyphs::MUSIC,
            Icon::Volume => glyphs::VOLUME,
            Icon::Bluetooth => glyphs::BLUETOOTH,
            Icon::Shuffle => glyphs::ARROWS_SHUFFLE,
            Icon::Repeat => glyphs::REPEAT,
            Icon::RepeatOne => glyphs::REPEAT_ONCE,
            Icon::Playlist => glyphs::PLAYLIST,
            Icon::PlaylistAdd => glyphs::PLAYLIST_ADD,
            Icon::Disc => glyphs::DISC,
            Icon::Microphone => glyphs::MICROPHONE_2,
            Icon::Queue => glyphs::LIST_NUMBERS,
            Icon::Restart => glyphs::REFRESH,
            Icon::Search => glyphs::SEARCH,
            Icon::Cloud => glyphs::CLOUD,
            Icon::PartlyCloudy { day: true } => glyphs::HAZE,
            Icon::PartlyCloudy { day: false } => glyphs::HAZE_MOON,
            Icon::Fog => glyphs::CLOUD_FOG,
            Icon::Rain => glyphs::CLOUD_RAIN,
            Icon::Snow => glyphs::CLOUD_SNOW,
            Icon::Storm => glyphs::CLOUD_STORM,
            Icon::Droplet => glyphs::DROPLET,
            Icon::Wind => glyphs::WIND,
            Icon::Sunrise => glyphs::SUNRISE,
            Icon::Sunset => glyphs::SUNSET,
        })
    }

    /// Draws it around `c`, `size` pixels per em: with its middle there, which is [`MIDDLE`]
    /// above its baseline, wherever the line's leading puts that.
    pub fn draw(self, fonts: &mut Fonts, p: &mut Painter, c: Point, size: f32, ink: Grey) {
        let Some(glyph) = self.glyph() else {
            if let Icon::Pen(width) = self {
                let reach = (size / 4.0) as i32;
                p.line(Point::new(c.x - reach, c.y + reach), Point::new(c.x + reach, c.y - reach), width, ink);
            }
            return;
        };
        let style = TextStyle { grey: ink, ..TextStyle::new(FontClass::Icons, size) };
        let text = fonts.layout(&[Span::new(glyph.to_string(), style)], None, Some(1));
        let top = c.y - (text.baseline() - MIDDLE * size).round() as i32;
        fonts.draw(p, &text, Point::new(c.x - text.width() / 2, top));
    }
}

/// How far above the baseline the icons have their middle, in ems: halfway between the icon
/// font's ascent and descent, which its glyphs are drawn around. Centring the line box instead
/// put them high by half the line's leading.
const MIDDLE: f32 = 0.4;

/// An icon on its own, doing nothing, in a square as wide as it's big.
pub struct IconView {
    icon: Icon,
    size: f32,
    grey: Grey,
}

pub fn icon(icon: Icon) -> IconView {
    IconView { icon, size: ROW_SIZE, grey: theme::INK }
}

impl IconView {
    /// Pixels per em, about three quarters of which it fills.
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    pub fn grey(mut self, grey: Grey) -> Self {
        self.grey = grey;
        self
    }
}

impl<M: 'static> Widget<M> for IconView {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(())
    }

    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        let side = self.size.ceil() as i32;
        c.constrain(Size::new(side, side))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        self.icon.draw(cx.fonts, p, Point::new(tree.size.w / 2, tree.size.h / 2), self.size, self.grey);
    }
}

/// Pixels per em of the icon on an [`AppTile`], and the height it's given.
const TILE_SIZE: f32 = 120.0;
const TILE_ICON: i32 = 100;
/// The same for a boxed one, with a line more to fit.
const BOXED_SIZE: f32 = BUTTON_SIZE;
const BOXED_ICON: i32 = 72;
const DETAIL: f32 = 28.0;

/// An app to open: an icon over its name, with nothing around them until it's
/// pressed. It's as wide as it's given.
pub struct AppTile<M> {
    icon: Icon,
    label: String,
    detail: Option<String>,
    boxed: bool,
    small: bool,
    primary: bool,
    on_press: Option<M>,
}

pub fn app_tile<M: Clone + Send + 'static>(icon: Icon, label: impl Into<String>) -> AppTile<M> {
    AppTile { icon, label: label.into(), detail: None, boxed: false, small: false, primary: false, on_press: None }
}

impl<M: Clone + Send + 'static> AppTile<M> {
    pub fn on_press(mut self, msg: M) -> Self {
        self.on_press = Some(msg);
        self
    }

    /// A line under the name: how it stands, say. One line, whatever it says, so that
    /// the tile stays the same size as it changes.
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// With a border and a smaller icon: for an action, not an app.
    pub fn boxed(mut self) -> Self {
        self.boxed = true;
        self
    }

    /// With the icon a boxed tile has: for more tiles in a row.
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    /// Filled in: the one to go for.
    pub fn primary(mut self) -> Self {
        self.primary = true;
        self
    }

    fn icon_size(&self) -> (f32, i32) {
        if self.boxed || self.small { (BOXED_SIZE, BOXED_ICON) } else { (TILE_SIZE, TILE_ICON) }
    }
}

#[derive(Default)]
struct TileState {
    press: Press,
    label: Option<TextLayout>,
    detail: Option<TextLayout>,
}

impl<M: Clone + Send + 'static> Widget<M> for AppTile<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(TileState::default())
    }

    fn focusable(&self) -> bool {
        self.on_press.is_some()
    }

    fn layout(&self, tree: &mut Tree, cx: &mut LayoutCx, c: Constraints) -> Size {
        let s: &mut TileState = tree.state_mut();
        let (_, ink) = colours(s.press.shown, self.primary);
        let (_, icon) = self.icon_size();
        let width = c.bounded_width().unwrap_or(icon + 2 * theme::SPACE_L);
        let room = Some((width - 2 * theme::SPACE_XS) as f32);
        let style = TextStyle { grey: ink, bold: self.boxed, ..theme::small() };
        let label = cx.fonts.layout(&[Span::new(&self.label, style)], room, Some(1));
        let mut height = icon + label.height() + 3 * theme::SPACE_S;
        s.label = Some(label);
        s.detail = self.detail.as_ref().map(|detail| {
            let quiet = if ink == theme::INK { theme::DARK } else { theme::LIGHT };
            let style = TextStyle { grey: quiet, ..TextStyle::new(FontClass::Sans, DETAIL) };
            cx.fonts.layout(&[Span::new(detail, style)], room, Some(1))
        });
        if let Some(detail) = &s.detail {
            height += detail.height();
        }
        c.constrain(Size::new(width, height))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let s: &TileState = tree.state();
        let r = Rect::new(0, 0, tree.size.w, tree.size.h);
        let (fill, ink) = colours(s.press.shown, self.primary);
        p.fill_rounded(r, theme::RADIUS, fill);
        if self.boxed {
            p.stroke_rounded(r, theme::RADIUS, theme::BORDER, theme::INK);
        }
        if cx.shows_focus(tree.id) {
            p.stroke_rounded(r, theme::RADIUS, theme::FOCUS, theme::INK);
            super::controls::focus_inside(p, r, theme::RADIUS, fill, self.boxed);
        }
        let (size, icon) = self.icon_size();
        self.icon.draw(cx.fonts, p, Point::new(r.w / 2, theme::SPACE_S + icon / 2), size, ink);
        let mut y = icon + 2 * theme::SPACE_S;
        if let Some(label) = &s.label {
            cx.fonts.draw(p, label, Point::new((r.w - label.width()) / 2, y));
            y += label.height();
        }
        if let Some(detail) = &s.detail {
            cx.fonts.draw(p, detail, Point::new((r.w - detail.width()) / 2, y));
        }
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        let size = tree.size;
        let live = self.on_press.is_some();
        let (status, fired) = tree.state_mut::<TileState>().press.event(size, live, cx, event);
        if fired && let Some(msg) = &self.on_press {
            cx.publish(msg.clone());
        }
        status
    }
}

/// A button showing an icon. Lit, it's filled: for something that's on.
pub struct IconButton<M> {
    icon: Icon,
    on_press: Option<M>,
    menu: Vec<(String, M)>,
    lit: bool,
    small: bool,
    enabled: bool,
    height: Option<i32>,
    width: Option<i32>,
    bare: bool,
    instant: bool,
    /// A back arrow for the one before, not the screen's way back.
    previous: bool,
}

pub fn icon_button<M: Clone + Send + 'static>(icon: Icon) -> IconButton<M> {
    IconButton { icon, on_press: None, menu: Vec::new(), lit: false, small: false, enabled: true, height: None, width: None, bare: false, instant: false, previous: false }
}

impl<M: Clone + Send + 'static> IconButton<M> {
    pub fn on_press(mut self, msg: M) -> Self {
        self.on_press = Some(msg);
        self
    }

    /// Pressed, it offers these, and sends the chosen one's message: for actions there's no
    /// room to have a button each for.
    pub fn menu(mut self, items: impl IntoIterator<Item = (impl Into<String>, M)>) -> Self {
        self.menu = items.into_iter().map(|(label, msg)| (label.into(), msg)).collect();
        self
    }

    /// Being pressed doesn't show: for one whose press replaces the screen right after. A
    /// full refresh has to wait for the updates on their way to the panel, and showing a press and
    /// then showing it let go would be most of the wait.
    pub fn instant(mut self) -> Self {
        self.instant = true;
        self
    }

    pub fn lit(mut self, lit: bool) -> Self {
        self.lit = lit;
        self
    }

    /// The smallest that's still easy to hit.
    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// This tall, for keys that make up a pad.
    pub fn tall(mut self, height: i32) -> Self {
        self.height = Some(height);
        self
    }

    /// This wide.
    pub fn wide(mut self, width: i32) -> Self {
        self.width = Some(width);
        self
    }

    /// A back arrow that goes to the one before, such as the month before, rather than being
    /// the screen's way back: Back doesn't press the button.
    pub fn previous(mut self) -> Self {
        self.previous = true;
        self
    }

    /// Without a border: only the icon, until the button's pressed.
    pub fn bare(mut self) -> Self {
        self.bare = true;
        self
    }

    fn live(&self) -> bool {
        self.enabled && (self.on_press.is_some() || !self.menu.is_empty())
    }
}

impl<M: Clone + Send + 'static> Widget<M> for IconButton<M> {
    fn state(&self) -> Box<dyn Any + Send> {
        Box::new(Press::default())
    }

    fn focusable(&self) -> bool {
        self.live()
    }

    /// A back arrow that does something is the screen's way back.
    fn back(&self) -> bool {
        self.icon == Icon::Back && !self.previous && self.live()
    }

    fn layout(&self, _: &mut Tree, _: &mut LayoutCx, c: Constraints) -> Size {
        let side = if self.small { theme::TOUCH } else { theme::ROW };
        c.constrain(Size::new(self.width.unwrap_or(side), self.height.unwrap_or(side)))
    }

    fn paint(&self, tree: &Tree, cx: &mut PaintCx, p: &mut Painter) {
        let press: &Press = tree.state();
        let r = Rect::new(0, 0, tree.size.w, tree.size.h);
        let (fill, ink) = colours(press.shown && !self.instant, self.lit && self.live());
        let (border, ink) = match (self.live(), self.bare) {
            (true, _) => (theme::INK, ink),
            (false, false) => (theme::MID, theme::MID),
            (false, true) => (theme::MID, theme::LIGHT),
        };
        p.fill_rounded(r, theme::RADIUS, fill);
        if !self.bare || cx.shows_focus(tree.id) {
            p.stroke_rounded(r, theme::RADIUS, if cx.shows_focus(tree.id) { theme::FOCUS } else { theme::BORDER }, border);
        }
        if cx.shows_focus(tree.id) {
            super::controls::focus_inside(p, r, theme::RADIUS, fill, !self.bare);
        }
        self.icon.draw(cx.fonts, p, Point::new(r.w / 2, r.h / 2), BUTTON_SIZE, ink);
    }

    fn event(&self, tree: &mut Tree, cx: &mut EventCx<M>, event: &Event) -> Status {
        if !for_me(cx) {
            return Status::Ignored;
        }
        if let Event::Menu(i) = *event {
            if let Some((_, msg)) = self.menu.get(i) {
                cx.publish(msg.clone());
            }
            return Status::Handled;
        }
        let size = tree.size;
        let (status, fired) = tree.state_mut::<Press>().event(size, self.live(), cx, event);
        if fired && !self.menu.is_empty() {
            let labels = self.menu.iter().map(|(label, _)| label.clone()).collect();
            cx.open_menu(Rect::new(0, size.h, size.w, 0), labels, crate::widget::MenuKind::List);
        } else if fired && let Some(msg) = &self.on_press {
            cx.publish(msg.clone());
        }
        status
    }
}

#[cfg(test)]
mod press_tests {
    use std::time::Duration;

    use super::*;
    use crate::input::{Touch, TouchPhase};
    use crate::runtime::Ui;

    /// The number of updates sent to the panel for a press, and the messages it sent.
    fn pressed(button: IconButton<u8>) -> (usize, Vec<u8>) {
        let mut ui = Ui::new(button.on_press(7).into(), 100, 100);
        ui.render();
        let mut updates = 0;
        for (phase, at) in [(TouchPhase::Down, 10), (TouchPhase::Up, 20)] {
            ui.touch(Touch { finger: 1, at: Point::new(5, 5), phase }, Duration::from_millis(at));
            updates += ui.render().len();
        }
        (updates, ui.output())
    }

    #[test]
    fn a_press_shows_unless_its_instant() {
        assert_eq!(pressed(icon_button(Icon::Back)), (2, vec![7]));
        assert_eq!(pressed(icon_button(Icon::Back).instant()), (0, vec![7]));
    }
}

#[cfg(test)]
mod placing_tests {
    use super::*;
    use crate::runtime::Ui;
    use crate::widget::Element;

    #[test]
    fn the_middle_is_halfway_between_the_icon_fonts_ascent_and_descent() {
        let font = swash::FontRef::from_index(crate::text::ICONS, 0).unwrap();
        let m = font.metrics(&[]);
        let middle = (m.ascent - m.descent) / 2.0 / f32::from(m.units_per_em);
        assert!((middle - MIDDLE).abs() < 0.001, "the icon font's middle is {middle} em");
    }

    #[test]
    fn a_chess_piece_sits_in_the_middle_of_its_square() {
        // A king's ink runs from 0.004 to 0.796 em above the baseline: as much above the middle
        // as below.
        let king = Icon::Chess { piece: ChessPiece::King, filled: true };
        let mut ui = Ui::new(Element::<()>::new(icon(king).size(160.0)), 200, 200);
        ui.render();
        let frame = ui.frame();
        let inked: Vec<i32> = (0..200).filter(|&y| (0..200).any(|x| frame.get(x, y) < 128)).collect();
        let (top, bottom) = (inked[0], inked[inked.len() - 1]);
        assert!(((top + bottom) - 199).abs() <= 2, "the king runs from {top} to {bottom} in a square of 200");
    }
}
