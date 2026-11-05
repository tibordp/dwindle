# The UI: compositor and toolkit

A living design document. It describes what we're building and why; it
changes as decisions are made. Items marked **(open)** aren't decided yet.

## Goals

- **Built for e-ink from the start.** Every redraw costs latency, flashing,
  ghosting and power, so refresh is part of the design, not an
  implementation detail.
- **Full-screen apps.** No tiling and no overlapping windows; overlays for
  system UI only.
- **Standard widgets** (button, checkbox, text field, list) with focus and
  event routing, and key presses as a first-class concept, whatever
  produces them: the on-screen keyboard now, a USB keyboard or VNC later.
- **Layout** built on rows, columns, grids and scroll containers.
- **A flat, simple, consistent look.**
- **Self-contained components**: React's encapsulation of state and
  behaviour, in a form that suits Rust.

Not goals: CJK text (for now), images (after the MVP), dark mode, a
system-wide landscape mode, autocorrect or suggestions.

## Architecture

```
 compositor (the UI thread)
   layers, damage, refresh scheduling, input routing, focus owner
    ├─ app layer: exactly one visible, full screen
    └─ system overlays: keyboard, system sheet, zzz
 toolkit (inside each app's task)
   component tree, layout, painting into the layer, event routing
```

- **The compositor deals in layers, never widgets.** A layer is an opaque
  buffer, a rectangle on screen and a z-order. Content that isn't drawn
  with the toolkit (a canvas, a VNC client) fits without special cases.
- **Apps render in their own tokio task** into their own buffer and present
  damage. A slow app can't hold up the keyboard. Because a task may move
  between threads, everything in a component is `Send`: its props, state,
  messages and the futures of its tasks.
- **The system UI is built with the toolkit too**: the sheet, the keyboard
  and the zzz are tasks with layers like any app, and only their z-order
  and the routing rules are special. That makes them the toolkit's first
  stress test.
- **An app can be in a process of its own**, so that if it fails, it alone is gone.
  The binary runs itself as `dwindle app NAME ...`, and the same tree loop runs there.
  In PID 1 a relay stands in for the tree, with the same input and the same messages,
  so the host and the compositor don't know the difference. Between them is a socket
  for messages, and a screenful of pixels in a file both have mapped: the app writes
  what changed, says so, and doesn't write again until told the pixels were taken. It
  gets less CPU than PID 1, a limit on memory, and it's the first the kernel kills if
  it runs out. PID 1 kills what doesn't stop within a second of its socket closing.
  One that ends by itself while in front is replaced by a page saying so, which can
  open it again but doesn't by itself; behind others, it just starts afresh next time.
  Going home and opening another app go over the UI socket.
- **Everything else an app asks of the system goes through `dwindle-api`**
  (`crates/api`), interfaces with typed calls, the same in PID 1 or in a process of its
  own. An app lists what it imports in the table in `src/apps`, and in its own process
  gets only that; apps in PID 1 aren't checked. What it's given, such as a hold, lasts as
  long as its handle, and PID 1 lets go of everything when an app's process ends, so a
  crash can't leave the system stuck awake. Calls go by interface name and method
  number, as other interfaces can come from elsewhere than the system. Those answered
  at once can be waited on from anywhere, as `clock::local` is while painting; the rest
  are futures, and dropping one cancels it. An app can only run in a process of its own
  (`process` in that table) if it uses nothing of PID 1's but through this, as PID 1's
  statics are all empty anywhere else, and those apps are in their own crate,
  `crates/apps`, which can't name them. It runs as a user of its own, numbered by its
  name, with `/var/local/apps/NAME` to itself; the user store's group comes with
  importing the store. Device nodes other than `null`, `zero` and the random ones are
  root's, as is `/var/local/dwindle`. `app check NAME` in the shell tries the things it
  shouldn't be able to, as that app.
- **Apps can offer each other things.** An app lists what it takes in the same table
  (`exports`): for `dwindle:open`, kinds of file by extension. Another calls `open::file`
  without saying who for, and PID 1 picks the app, asks with a dialog if there are several,
  starts it if need be and brings it to the front. What goes across is the open file,
  through the socket, so an app with no access to the store can read that one file. An
  app gives up its place with `Request::Back`: what opened it stays running behind it
  until then, even if it would otherwise stop, and going home or to some other app
  forgets all that. A computer wanting the store kills any app holding a file on it that
  was given to it, as it doesn't import the store; one that does is left to finish.

### Crates

| Crate | Contents | Runs on |
|---|---|---|
| `dwindle-ui` | drawing, text, layout, widgets, the component runtime, and the compositor's core (layers, damage, refresh policy, ghosting, input routing) behind a `Panel` trait | Mac and Kindle |
| `dwindle-apps` | the system UI and the apps, reaching device services only through a narrow `Services` trait (Wi-Fi, power, light, settings) | Mac and Kindle |
| `dwindle` | PID 1 and the Linux services; implements `Panel` for the EPDC and touchscreen, and `Services` for real | Kindle |
| `dwindle-sim` | a Mac window; implements `Panel` and a fake `Services` | Mac |

The compositor core and its `Panel` backend are split the way the power
controller's `Core` and `Backend` are: the decisions are pure and testable,
the hardware is behind a trait.

## Compositor

### Layers and presenting

- One app layer is visible at a time, at the bottom. System overlays sit
  above it. All layers are **opaque**; translucency on e-ink is just grey
  mud and complicates damage.
- An app paints into its buffer, then **presents a list of damaged
  rectangles with an update kind**. That only records the change.
- **Commits decide what goes to the panel.** Presenting, showing and hiding
  layers send nothing. Once the compositor has handled all the messages
  waiting, it looks at everything that changed and composes as few updates as
  it takes. Where they overlap, the strongest takes the area: Full, then
  Content, then the fast kinds. Nobody has to know what else is about to
  happen, and pixels are read at the commit, so nothing goes out stale.
- **A change that depends on a layer still painting waits for it**, and it all
  goes out as one: an app coming to the front, the keyboard and the app making
  room for it, the app taking the room back as the keyboard goes, the sheet and
  the power menu. A layer shows from the moment it's asked to, for touches, and
  the commit waits until it has presented, for at most a second, so a stuck app
  can't freeze the screen.
- **A panel thread sends updates to the controller.** Sending blocks while
  the controller is busy; whatever queues up meanwhile goes out together,
  with rectangles of one waveform merged where their union wastes little
  area. Overlapping isn't reason enough to merge: a stroke's segments
  overlap at their joints, and their union is the whole stroke, slow to
  process and in every later update's way.
- **An app runs from when it's first opened.** Each declares what becomes of it
  when it goes to the back: `Hidden::Keep` goes on running without painting, told
  `Phase::Hidden`, and `Hidden::Stop` is gone, with its memory and whatever it was
  doing, and starts afresh next time. Either way, opening one asks it to paint,
  and the commit waits for it, so it's one full refresh.
- **Landscape is per app**, opted into by the app (the trackpad, signage and
  the like), with the screen's top edge on the right as it's held. Its buffer
  is 1448×1072; the compositor rotates damaged rectangles as it copies them,
  and rotates touches back. The shell and every system overlay are portrait
  only, and the system sheet's swipe stays where it is, which for a landscape
  app is in from the right-hand edge.

### Update kinds

Apps say what kind of change an update is; the compositor picks the
waveform.

| Kind | For | Waveform | Cleaned up later |
|---|---|---|---|
| Content (default) | text and UI changing | GL16: greys, no flash on white | no |
| Feedback | presses, toggles, keystrokes | DU: fast, black and white | yes |
| Motion | dragging, smooth scrolling | A2: fastest, black and white | yes |
| Full | page turns, clearing ghosting | GC16: flashes | no |

- **Fast now, clean later.** Rectangles updated with Feedback or Motion are
  remembered as rough. Once nothing has touched them for a few hundred
  milliseconds, the compositor redraws them at quality. Typing, scrolling
  and pressing all rely on this one mechanism.
- **Fast updates send black and white.** The controller takes what was
  last sent as what the panel shows, and drives only pixels that differ
  from it. Sent greys, a black-and-white waveform shows an approximation
  that the controller then believes is right, and the cleanup skips those
  pixels as unchanged. Thresholded first, the cleanup's greys differ and
  are driven. (Driving every pixel instead, the controller's full mode,
  flashes on this panel even with GL16.)
- **Ghosting is counted per tile** (64 px square). When a tile has had too
  many quality updates, the next content update covering it is promoted to
  a flash, widened to whole tiles so that it clears every one it touched.
  A commit counts once, however many pieces it goes out in. Fast updates
  don't count; their cleanup does, once. Switching apps flashes the whole
  screen anyway.
- **Nothing redraws by itself.** No blinking cursors, spinners or
  animations: each costs a refresh and power. Progress is shown in
  discrete steps.

### The system sheet

Apps get the entire screen; there is no always-visible bar. A clock on
e-ink would be wrong most of the time you looked at it, and many apps want
what they painted to stay up, through suspend too.

- It opens with **a swipe down that starts in the top 80 px** and travels at
  least 150 px. The strip is that wide because a finger coming off the bezel
  is first seen up to 64 px in. It's the only gesture the compositor reserves. A touch
  starting there is held back until the finger lifts: if it wasn't the swipe,
  the app gets all of it then, so a tap there works, a moment late. Every
  gesture that starts elsewhere goes straight to the app.
- The sheet is drawn once, when the finger lifts, as one full refresh of its
  layer. A tap anywhere else closes it and goes no further; so does sleeping,
  so a wake shows the app.
- It holds, top to bottom:
  - a status bar: the hostname, the clock, a battery bar and
    percentage;
  - the frontlight's brightness, 12 segments to tap or drag along, off at the
    left end, with the light following as the finger moves;
  - a row of icon buttons: **home** (back to the launcher), **Wi-Fi** (turns
    it on and off, filled while on, with all its waves when connected),
    **settings** (a gear, which opens the settings app) and **power**.
- Power offers its choices in a dialog: reboot (arm, then reboot), power off
  (arm, then power off) and reboot to recovery (reboot without arming, which
  comes up in stock). It's a layer of its own, as the sheet is too short to
  hold it, and while it's up nothing else answers.
- Before leaving, the whole screen says what's happening and the panel is
  allowed to finish, since e-ink keeps its last picture with no power. If
  arming fails, it stays up rather than coming back in stock.
- **Apps are switched in the launcher**, a full-screen app that's in front at
  boot and lists the others; the sheet's home button comes back to it, as one
  refresh of the whole screen once the launcher has painted.
- **A kiosk app can claim the top edge too.** The way out is then SSH,
  which fits the shell being the admin interface.
- The power button always suspends immediately, whatever is on screen;
  holding it for a second offers the power menu, over whatever is on screen.
  Held for very long, the hardware resets the device, however stuck it is.

### Suspend

By default a sleep screen covers everything, as most apps' last picture would soon
be out of date, like a clock. The compositor runs the suspend sequence as a sleep
step, with the app in front told `Phase::Sleeping` as it starts:

1. An app in front with something useful to show (`Asleep::Repaint`) has 500 ms to
   paint it; the sequence goes on once it has presented, or at the deadline. The
   sketch app takes its toolbar away like this, to leave just the drawing, a picture
   in a frame; the calendar, QR code and weather leave just the month, the code and the forecast.
2. Rough regions are cleaned up, so nothing stays jagged for the hours the
   screen may sit asleep.
3. For any other app (`Asleep::Screen`, declared in advance, not a round trip at
   suspend time), the **sleep screen** goes up with a full refresh: the moon, the
   device's name and how to wake it.
4. The compositor waits for every update sent to finish (they finish in
   any order), then holds the panel: nothing reaches it until the wake,
   while apps keep painting into their buffers.

Quiet wakes for timers leave the panel alone, unless the app in front has something
new to show and asks with `ui::show_asleep`, holding on to its timer's `Wake` until
that returns. That goes on with a full refresh, as it may be hours since the last.
The calendar does this at midnight and the weather app hourly, and signage could on any schedule. A full wake hides the sleep screen and shows
everything with one full refresh, which also clears whatever the panel
went through while asleep. The app in front is told `Phase::Waking` as it starts,
and that refresh waits for it, so a clock is right and an app that repainted is
back to its usual self, all in the same flash.

### The keyboard and the app underneath

When the on-screen keyboard appears, the app isn't resized; it's told which
part of the screen is covered (its **insets**).

1. If the focused widget (for a multi-line field, the line with the cursor)
   is covered, the nearest scroll container scrolls it into view, and the
   next one out if needed.
2. If nothing can scroll it, the toolkit **shifts the whole app up** just
   enough. Every app's root can be shifted, whether or not it asked for
   scrolling. It's a translation, not a relayout.
3. When the keyboard goes, the app shifts back.

A field that isn't covered costs nothing beyond drawing the keyboard.
Resizing would relayout and repaint every app every time, even when nothing
was covered.

How it runs:

- Every frame an app presents says what its focused widget wants from a
  keyboard (its purpose), if anything. When that changes, the compositor
  hands the keyboard's task a keyboard for the new purpose.
- Once the keyboard has painted, its layer is shown and the app is sent its
  insets. The app scrolls or shifts and presents that as a frame of its
  own. The two updates don't overlap, so the panel runs them side by side.
- When the field loses focus (a tap elsewhere, or the keyboard's hide key),
  the app is sent zero insets first. The keyboard's layer goes once the app
  has presented, so what shows under it is the app as it now is.
- The scroll containers bring the field to `SPACE_M` above the keyboard.
  Whatever they can't, the shift does, up to the keyboard's height.
- What the keyboard types goes to the app in front as key events; the
  hide key makes the app drop focus.

## Input

### Touch and gestures

- The compositor delivers **raw touches per finger** (down, move, up, with
  positions and timestamps) to the topmost layer under them.
- The touchscreen's reader corrects two habits of its controller. When one
  of two fingers lifts, it often reports the other twice for a few dozen
  milliseconds, a pixel or two apart: a new contact that close to a finger
  already down is that finger. At times it reports only one contact, so a
  finger landing as another lifts shows as the first jumping there: a
  nearly still contact jumping more than 120 px in one report is one finger
  lifting and another landing. Fast typing on the keyboard depends on both.
- The toolkit recognizes **tap**, **long-press** (about 500 ms without
  moving), **drag** (past about 35 px, 3 mm) and **fling** (turning pages
  in paged scroll containers). Widgets that want every finger themselves,
  like a canvas, get the raw touches.
- A finger going down finds the chain of interested widgets, innermost
  first. Once it moves past the threshold in a direction a scroll container
  scrolls, that container takes over and the others get a cancel. A tap
  fires on release, if the finger is still inside.
- **Pressed feedback** (inverting) shows immediately on the way down, except
  inside scroll containers, where it waits about 100 ms in case the touch
  becomes a scroll, so a scroll starting on a button doesn't flash it
  twice. A tap that lifts sooner still shows pressed, then fires.

### Keys

```rust
pub struct KeyEvent {
    pub key: Key,             // logical: what the key means
    pub text: Option<char>,   // what it types, shift and accents applied
    pub modifiers: Modifiers, // shift, ctrl, alt, meta
    pub state: KeyState,      // pressed or released
    pub repeat: bool,
    pub code: Option<Code>,   // physical position, hardware keyboards only
}

pub enum Key {
    Char(char),
    Enter, Backspace, Delete, Tab, Escape,
    Left, Right, Up, Down, Home, End, PageUp, PageDown,
    F(u8),
}
```

- Every source produces this one type. Key events go to the focused layer
  (the app, unless the sheet is open), there to the focused widget first,
  then up through its ancestors (Escape closes a dialog, apps have
  shortcuts). A widget can consume everything, as a terminal does, so Tab
  and Escape never escape it.
- **The keyboard is coupled to fields only by a purpose hint**: text,
  number, email, URL, password, PIN or terminal. It chooses the layout and
  never sees the text.

### Focus

- **A tap moves focus only to widgets that want typing.** Buttons and
  checkboxes can take focus from the keyboard (Tab), but tapping them
  doesn't take it from a field; otherwise tapping a button beside the field
  would hide the keyboard and shift the app back. Tapping empty space blurs
  the field and hides the keyboard.
- Tab and Shift-Tab move in tree order.
- The focus ring shows only when focus moved by keyboard, like CSS's
  `:focus-visible`; with touch, a text field shows only its cursor.
- An open dialog keeps focus inside: a widget it opens over loses focus (so
  the keyboard goes) and gets it back when the dialog closes.
- **(planned)** An `.autofocus()` prop.

## Components

The app model is Elm-shaped (state, messages, `update`, `view`), with
components that own their state and behaviour the way React components do.
There are no hooks: a component's state is one struct, and nothing depends
on calls happening in the same order.

```rust
/// The networks in range, scanned when it appears and on request. The
/// parent hears only which one was picked.
pub struct NetworkPicker<M> {
    on_pick: fn(Vec<u8>) -> M,
}

#[derive(Default)]
pub struct State {
    networks: Vec<Bss>,
    scanning: bool,
    error: Option<String>,
}

pub enum Msg {
    Scan,
    Scanned(io::Result<Vec<Bss>>),
    Pick(Vec<u8>),
}

impl<M: 'static> Component for NetworkPicker<M> {
    type State = State;
    type Msg = Msg;
    type Out = M;

    fn mount(&self, state: &mut State) -> Task<Msg> {
        scan(state)
    }

    fn update(&self, state: &mut State, msg: Msg) -> Update<Msg, M> {
        match msg {
            Msg::Scan => return Update::task(scan(state)),
            Msg::Scanned(found) => {
                state.scanning = false;
                match found {
                    Ok(found) => state.networks = found,
                    Err(e) => state.error = Some(e.to_string()),
                }
            }
            Msg::Pick(ssid) => return Update::emit((self.on_pick)(ssid)),
        }
        Update::none()
    }

    fn view(&self, state: &State) -> Element<Msg> {
        let networks = state.networks.iter().map(|b| {
            list_item(b.name()).detail(format!("{} dBm", b.signal_dbm)).on_press(Msg::Pick(b.ssid())).key(b.bssid)
        });
        column([
            row([
                text("Networks").style(theme::title()).into(),
                button(if state.scanning { "Scanning…" } else { "Scan" }).enabled(!state.scanning).on_press(Msg::Scan).into(),
            ])
            .into(),
            expand(scroll(column(networks))).into(),
            text(state.error.clone().unwrap_or_default()).into(),
        ])
        .into()
    }
}

fn scan(state: &mut State) -> Task<Msg> {
    state.scanning = true;
    Task::future(async { Msg::Scanned(services().wifi().scan().await) })
}
```

- **State lives in the retained tree**, at the component's position, not in
  the parent. The component's struct is its props, rebuilt on every
  `view`; its `State` persists.
- **Identity** is the position in the tree, plus `.key(…)` in lists.
- **Lifecycle:** state is created and `mount` runs when the component first
  appears. When it leaves the tree, its state is dropped and its tasks and
  subscriptions are cancelled.
- **Outputs** go to the parent through callbacks (`on_pick` above);
  everything else stays inside. What an app's root outputs goes to the system as
  a `Request`: to open another app, say, or for the power menu.
- **Phases:** `Component::phase` is told when the tree is `Shown`, `Hidden`,
  `Sleeping`, `Waking`, `Covered` or `Uncovered` (the sheet or the power menu has
  opened over it), all the way down. A tree starts out shown.
- **Local re-render:** when a component's state changes, only its `view`
  runs again. **(planned)** Props that are `PartialEq` and unchanged skip
  `view` altogether; for now a parent's render renders its components too.
- **Views are elements:** `view` returns an `Element<Msg>`, and every widget
  turns into one with `.into()` (or `.key(…)` in lists). Under the hood the
  runtime reconciles each new element tree against the retained one, by
  widget type and position or key, as React does with fibers.
- **External events** (Wi-Fi status, a followed setting) arrive through
  subscriptions, so `update` stays the only place state changes.
- **Widgets keep their own interaction state** (cursor, selection, scroll
  offset, pressed). A text field is controlled for its value only.
- **The app is the root component**, with nothing to emit.
- Callbacks are `fn` pointers in this sketch, which a message constructor
  like `Msg::Picked` fits. They may be generalized to closures; props then
  need an explicit comparison.
- A JSX-like macro may come later, purely as syntax over the builders.

### Widgets for the MVP

Text (rich), button, icon button, app tile, checkbox, text field (single line), list
item (with an icon, if wanted), a list of facts (labels and values, closer together), tabs, icon, text area, slider, meter, chart (a line over bars), tail, page, row, column, grid, corner, expand, space, rule, scroll container
(paged), modal dialogs, a sketchpad (fingers drawing), a trackpad (fingers
moving a pointer on something else, which paints nothing as they do), and a picture. **(planned)** A general canvas (raw touches
and drawing).

### Dialogs

A modal dialog is a box in the middle of the screen: an optional title, some
text and a set of buttons, side by side if their labels fit and one under
another if not.

```rust
let asking = s.confirming.then(|| {
    dialog("Forget this network?").title("Forget").button("Keep", Msg::Keep).primary("Forget", Msg::Forget)
});
modal(content, asking).into()
```

- **It belongs to the app, not the compositor.** `modal` goes at the root of a
  view, the app's state says whether there's a dialog, its buttons send
  ordinary messages, and the app closes it by handling them. It's painted
  into the app's frame like anything else.
- **Opening and closing it is one full refresh of its box.** Left to the
  frame diff, closing one is a couple of dozen small updates around a press
  still being cleaned up, and partial updates leave a ghost of the box and of
  what was under it, plainest around a filled button.
- Nothing behind it answers. A tap outside does nothing: a dialog is answered
  with its buttons. A finger already down on something behind it when it
  opens gets a cancel when it lifts, so that press doesn't fire.

### Selection, the clipboard and context menus

- **Selecting:** fields and the text area can always be selected; `text`, `tail` and
  `fit_text` opt in with `.selectable()`. A long press takes a word, or all of it for
  `fit_text`, and handles adjust it. It's shown inverted, as grey wouldn't survive the
  fast updates a drag uses. A selectable `tail` holds still while there's a selection.
- **Context menus** are a surface of their own in the runtime, painted over the tree.
  `context_menu(child).item("Rename", Msg::Rename)` puts one on anything: a long press
  opens a list at the finger, and what's inside goes on working otherwise. A touch off
  the list closes it and does nothing else. It's not for text that can be selected,
  which has a long press of its own. A widget can open one itself with `cx.open_menu`:
  above what it's for if there's room, below if not, and always above the keyboard.
  Its choices come back as `Event::Menu`. Selection's menu is a strip of actions that
  lets other touches through: one on the same widget leaves it open, so a tap can put
  the cursor where Paste is to go, and the menu follows the cursor. One on anything
  else closes it and carries on.
- **The clipboard** is held by the host, in memory, shared between trees and asked for
  by message. Secret fields can't be selected, only pasted into. The shell's
  `clipboard` reads and sets it, to paste from another machine.

### Pages

`page(id, content)` is one screenful of an app with several. Going to a page with
another id starts it afresh, its scroll positions and fields too, and shows it
with one full refresh of the screen. It's for going somewhere, as in the settings
app; changes within a page stay partial.

`tabs(labels, selected)` is a row of labels to go between pages that are all at
the same level. The app keeps which one is chosen and puts what goes with it in a
`page`, leaving the tabs outside so that they stay where they are. It acts as the
finger comes down and shows no press first: the full refresh that follows would
have to wait for that to reach the panel. It goes at the bottom of the screen, as
presses in the top 80 px are held back in case they're the system sheet's swipe.

### Frames and damage

- **Whole frames, compared.** After an app message, a finished task or a
  focus change, the runtime lays out and paints the whole frame and
  compares it with the last one: whatever differs is the damage. It is as
  small as the visible change, whatever caused it, and no widget tracks
  what it invalidated. Content changes go out in 16 px tiles merged into
  rectangles.
- **Marked changes, repainted alone.** Widgets mark the areas whose change
  is feedback (a press, a keystroke) or motion (a drag, a stroke). When
  nothing but marked changes happened, only those areas are painted again
  and compared; a stroke costs as much as the stroke, not the screen. A
  widget that changes how it looks in an event either marks the change or
  asks for the whole frame (`invalidate`).
- **Fast changes go out exactly.** Changes in tiles a marked area touches
  go out as that kind, as exactly as the pixels changed, never rounded to
  tiles: many small fast updates follow each other there, and the panel
  makes overlapping ones wait.
- **The panel collides per pixel.** The controller holds back an update
  whose pixels a running update is still changing. Content shown fast must
  therefore not change the same pixels twice in quick succession: strokes
  are drawn solid, never antialiased, so where segments join, pixels
  already drawn stay as they are.

## Layout

- **Row and Column** (spacing, alignment, flexible sizes), **Grid** (fixed,
  fractional and content-sized tracks), **Scroll**.
- Our own implementation, a few hundred lines. All coordinates are whole
  pixels, so edges stay crisp.
- **Scroll containers turn pages**: the content stays put while the finger
  moves, and letting go turns a page, in one quality update. There's no
  scrolling that follows the finger: moving the whole view live is a
  stream of fast updates the panel can't keep up with.

## Drawing

- Our own rasterizer.
- **Surfaces are 8-bit grey**, like the framebuffer. Quantizing to what the
  panel shows happens at the end, depending on the update: 16 levels for
  quality updates, a threshold for black-and-white ones.
- **Primitives:** filled and outlined rectangles, rounded rectangles, lines
  of any thickness, circles, glyphs. No general path rasterizer.
- **Antialiasing only on edges off the pixel grid:** rounded corners,
  circles, diagonal lines, glyphs.
- **Clipping** is a stack of rectangles.
- **Icons come from an icon font** in the icons font class, through the text
  pipeline: Tabler's, cut down by `scripts/icons.sh` to the icons actually used, so
  the rest never enters the repo or the binary. To add one, name it there and run
  it again. The pens' stroke widths in the sketch app are the one thing still drawn.
- **Images after the MVP:** decoding (`png`, `zune-jpeg`) and dithering to
  16 greys once, at decode time (Floyd–Steinberg for photos, ordered for
  anything partly redrawn).

## Typography

- **Scripts:** Latin, Greek and Cyrillic. CJK may be revisited.
- **Font classes, not fonts.** Apps choose a class (sans for the UI, serif
  for reading, monospace, icons) with a weight, a style and a size from the
  theme. Rich-text spans name classes too. That keeps the look consistent,
  and lets a reduced build (a recovery variant) embed subsets with only the
  characters it needs.
- **Rich text** (styled spans within a paragraph) from the start.
- **The pipeline:** font selection and fallback, shaping, bidirectional
  text, Unicode line breaking, wrapping with ellipsis and line limits,
  rasterizing with a glyph cache, and editing (grapheme-aware cursor
  movement, hit-testing, selection).
- **parley does layout and editing**, behind a narrow interface of our own:
  a `Text` widget holding a cached `Layout` that it measures and paints
  from, and a text field driving parley's plain editor with key events.
  Nothing else in the toolkit sees parley.
  - Its `Layout` is a plain value built from styled ranges (or a nested
    tree), then broken into lines and aligned; justification is there for
    a reader.
  - Inline boxes reserve room in a line for non-text, such as an icon
    mid-sentence.
  - It has no ellipsis: the `Text` widget truncates the last line that fits
    and lays it out again with "…".
- **We rasterize glyphs** with swash (outlines, no hinting) into our own
  glyph cache, keyed by font, glyph and size, so the contrast curve below
  is ours to apply.
- **For the panel:** no hinting at 300 ppi, whole-pixel baselines, and a
  contrast curve on glyph coverage, tuned by eye on the device, because
  antialiased text looks thin and grey there.
- **Layouts are cached** per text widget and redone only when the text, its
  style or the width changes.
- **Fonts are embedded**, all OFL-licensed: candidates are Noto Sans, Inter
  or Atkinson Hyperlegible for the UI, and Literata for reading.
  **(open)** which, judged on the panel. Until then the classes use
  placeholders already in the build: Ubuntu Light for sans, Hack for
  monospace, with bold and italic synthesized.
- Hyphenation, justification and paging are left for a reader app.

## Theme

- **Sizes in pixels**: dwindle targets one device. Spacing 8–100 px; touch
  targets at least 80 px (about 7 mm). Type sizes are settled on the panel.
- **Grey tokens, never raw values**, each exactly one of the panel's 16
  levels: ink `00`, dark `44`, mid `88`, light `CC`, paper `FF`. A canvas may
  paint any grey.
- **Interactive states are black and white only**, since fast updates show
  nothing else: pressed is inverted, selected is inverted or marked with a
  thick bar.
- **Borders** 2 px (hairlines, separators), 3 px (controls), 6 px (focus
  ring). **Corners** gently rounded, one radius everywhere.
- No dark mode.

Widgets:
- **Button:** 3 px ink border on paper with ink text; primary buttons filled
  ink with paper text; pressed inverted; disabled in mid.
- **Checkbox:** a square with a 3 px border; checked is filled ink with a
  paper check mark from the icon font.
- **Text field:** a box with a 2 px border, 4 px while focused; a 3 px ink
  cursor that never blinks; inverted selection; placeholder in mid.
- **List item:** a full-width row at least 8 mm tall with a light
  separator; pressed inverted.

The look will be judged once it can be seen, and is easy to change.

## The on-screen keyboard

- Full width, five rows of 96 px with 8 px gaps (528 px). QWERTY under a
  row of digits, so passphrases need no page switch.
- Shift capitalizes the next letter; a double tap (within 400 ms) is caps
  lock. `?123` switches to a page with every other ASCII symbol.
- **Layouts follow the purpose hint:** a keypad four keys wide for numbers
  (with `-`, `.` and `,`) and for PINs (digits only); `@` beside the space
  bar for email, `/` for URLs; passwords never capitalize.
  **(planned)** A **terminal** variant adds Ctrl, Alt, Esc, Tab, arrows,
  PgUp/PgDn, Home/End and F-keys, with latching modifiers (a double tap
  locks them); normal fields never get it. For now a terminal gets the
  text layout.
- **(planned)** **Long-press for accents:** variants appear over the
  neighbouring keys, inside the keyboard's own area; slide onto one and
  release.
- Keys invert with a Feedback update while held and send on release, so
  sliding off cancels. The gaps between keys count toward the nearest key.
  Backspace repeats while held: after 500 ms, then every 80 ms.
- A hide key puts the keyboard away; the field loses focus.
- A generic keyboard: no automatic capitals, autocorrect or suggestions.
- It's one widget, laying out and painting its own keys: a press changes one
  key's rectangle and nothing else, and the keyboard tracks each finger.
  It runs in a `Ui` whose root publishes what was typed, and gets a new
  root when the purpose changes.
- It appears when a widget with a purpose hint gets focus and no hardware
  keyboard is attached. **(planned)** Telling whether one is; on the device
  there's never one yet.
- Typed characters show in the field with a Feedback update, like every
  change the field marks, and are cleaned up once typing pauses.
- **(open)** The keyboard in a landscape app; for now, landscape apps get no
  on-screen keyboard.

## Remote access

The screen can be seen and used over the network with VNC, if it's turned on in Settings,
with a password if it's been given one: main build only. It's a copy of what's sent to the panel, kept up
only while the service is on, so it shows what the panel shows, and a viewer costs the
panel nothing. Its pointer is one finger, so no pinching, and its keyboard goes to the app
in front. It keeps the system awake while connected, as an SSH session does. It can listen
only on the Kindle itself instead, to be reached through an SSH tunnel. A landscape app
turns the view and the pointer with it, for a client that can take a change of size. The
system's own layers come sideways over one, as they do on the device held that way.

## The simulator and tests

- **The simulator** is a Mac window showing the 1072×1448 screen, scaled.
  The mouse is one finger, and a modifier key adds a second. The Mac's
  keyboard types too; Ctrl-K says whether it counts as a hardware keyboard,
  which keeps the on-screen one away.
- **It behaves like the panel:**
  - each waveform's latency (about 120 ms for DU, 300 ms for GL16, 450 ms
    for GC16);
  - a visible flash for full refreshes;
  - fast updates shown in black and white until their cleanup.
- **A debug overlay outlines each update** with its kind.
- The fake `Services` behaves plausibly (a scan returns a few networks after
  two seconds).
- **Tests run natively on the Mac** for `dwindle-ui` and `dwindle-apps`:
  - snapshot tests that render trees headlessly and compare them to
    reference images in the repository, with a command to accept intended
    changes;
  - damage assertions ("toggling this checkbox damages only its rectangle").
- **The reduced build** picks a character set per font class with feature
  flags. Subset fonts are generated with a script (fonttools through `uv`)
  and committed, so the build needs no extra tools.

## Order of work

1. ~~Spike cosmic-text against parley~~: parley.
2. ~~Workspace and `dwindle-ui`'s foundations: surfaces, the rasterizer,
   text, the compositor core with the update kinds, fast-then-clean and
   ghosting, input routing. The simulator.~~
3. ~~The component runtime, layout, the MVP widgets and the theme.~~ Not
   yet: subscriptions, skipping unchanged props. The canvas is a
   sketchpad for now.
4. ~~The compositor on the device: the EPDC backend, layers, the suspend
   sequence. The existing status and sketch apps ported onto it.~~
5. ~~The on-screen keyboard and the app shift.~~ Not yet: long-press
   accents, the terminal variant, telling whether a hardware keyboard is
   attached.
6. ~~The launcher and the system sheet.~~ Not yet: a kiosk app claiming the top
   edge.
7. ~~The first real app: settings, with Wi-Fi (list networks, enter a passphrase
   on the on-screen keyboard, join), the light, power, time and the device.~~
