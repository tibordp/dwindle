# The UI: compositor and toolkit

How the UI is built, and why. Plans not built yet are in [TODO.md](../TODO.md).

## Goals

- **Built for e-ink from the start.** Every redraw costs latency, flashing,
  ghosting and power, so refresh is part of the design, not an
  implementation detail.
- **Full-screen apps.** No tiling and no overlapping windows; overlays for
  system UI only.
- **Standard widgets** (button, checkbox, text field, list) with focus and
  event routing, and key presses as a first-class concept, from any
  source: the on-screen keyboard or VNC.
- **Layout** built on rows, columns, grids and scroll containers.
- **A flat, simple, consistent look.**
- **Self-contained components**: React's encapsulation of state and
  behaviour, in a form that suits Rust.

Not goals: dark mode, a system-wide landscape mode, autocorrect or suggestions.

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
  the changed pixels, says so, and doesn't write again until told the pixels were taken. It
  gets less CPU than PID 1, a limit on memory, and it's the first the kernel kills if
  it runs out. PID 1 kills an app that doesn't stop within a second of its socket closing.
  One that ends by itself while in front is replaced by a page saying so, which can
  open it again but doesn't by itself; behind others, it just starts afresh next time.
  Going home and opening another app go over the UI socket.
- **Everything else an app asks of the system goes through `dwindle-api`**
  (`crates/api`), interfaces with typed calls, the same in PID 1 or in a process of its
  own. An app lists its imports in the table in `src/apps`, and in its own process
  gets only that; apps in PID 1 aren't checked. A resource it's given, such as a hold, lasts
  as long as its handle, and PID 1 lets go of everything when an app's process ends, so a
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
- **Apps can offer each other things.** An app lists the requests it takes in the same table
  (`exports`): for `dwindle:open`, kinds of file by extension. Another calls `open::file`
  without saying who for, and PID 1 picks the app, asks with a dialog if there are several,
  starts it if need be and brings it to the front. PID 1 passes the open file
  through the socket, so an app with no access to the store can read that one file. An
  app gives up its place with `Request::Back`: the app that opened it stays running behind it
  until then, even if it would otherwise stop, and going home or to some other app
  forgets all that. A computer wanting the store kills any app holding a file on it that
  was given to it, as it doesn't import the store; one that does is left to finish.

### Crates

| Crate | Contents | Runs on |
|---|---|---|
| `dwindle-ui` | drawing, text, layout, widgets, the component runtime, and the compositor's core (layers, damage, refresh policy, ghosting, input routing) behind a `Panel` trait | Mac and Kindle |
| `dwindle-api` | the requests an app can make of the system, on either side of a process boundary | Kindle |
| `dwindle-apps` | the apps in processes of their own, reaching the system only through `dwindle-api` | Kindle |
| `dwindle` | PID 1 and the Linux services; the system UI and the apps that stay in PID 1; implements `Panel` for the EPDC and touchscreen | Kindle |
| `dwindle-sim` | a Mac window; implements `Panel`, with a demo app | Mac |
| `dwindle-html` | HTML read into blocks of styled, linked text, for the browser | Mac and Kindle |
| `dwindle-term` | a terminal's grid from a program's output, and the widget that shows it | Mac and Kindle |
| `dwindle-ext3` | an empty ext3 filesystem, for a chroot's image | Mac and Kindle |
| `dwindle-shim` | `/sbin/init`, which chooses the slot to boot | Kindle |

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
  the controller is busy; the updates that queue up meanwhile go out together,
  with rectangles of one waveform merged where their union wastes little
  area. Overlapping isn't reason enough to merge: a stroke's segments
  overlap at their joints, and their union is the whole stroke, slow to
  process and in every later update's way. Merging takes each rectangle in
  turn into the set kept so far, so thousands of them (a terminal's every row
  changing) take milliseconds. If more than six of one waveform are left, they go
  as their box: each send blocks, and dozens (a terminal's columns of characters)
  would hold up a key pressed meanwhile for seconds, where one partial update
  drives only the pixels that changed all the same. A2 strokes, and full updates,
  stay as they are.
- **An app runs from when it's first opened.** Each declares what becomes of it
  when it goes to the back: `Hidden::Keep` goes on running without painting, told
  `Phase::Hidden`, and `Hidden::Stop` is gone, with its memory and the work it was
  doing, and starts afresh next time. Either way, opening one asks it to paint,
  and the commit waits for it, so it's one full refresh.
- **Landscape is per app**, opted into by the app (the trackpad), with the screen's top edge on the right as it's held. Its buffer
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

- **How long they take,** as the driver timed them on the Kindle at 20 °C: A2
  about 185 ms, DU 385 ms, GL16 and GC16 650 ms. An update of pixels that
  another is still changing waits for it, so a press and its release are two
  DUs end to end, however short the tap.
- **Fast now, clean later.** Rectangles updated with Feedback or Motion are
  remembered as rough. Once nothing has touched them for a few hundred
  milliseconds, the compositor redraws them at quality. Typing, scrolling
  and pressing all rely on this one mechanism. Feedback that was all black
  and white, which DU shows exactly, isn't remembered: there's nothing to
  clean up.
- **Black and white on purpose.** Something that changes often can be
  drawn so that it needs no cleanup: `fill_dots` stands in for a grey with
  black dots on white, and `threshold` makes the drawn pixels black and white,
  smooth edges and all. The games' boards are drawn this way, their dark
  squares and closed squares dotted, and a move goes out once, fast.
- **Not under a finger.** The cleanup waits while a finger is down, and for
  the same quiet after the last lifts: a press that's held would be cleaned
  up pressed, for nothing, and its release would wait for that to finish.
  A finger that only rests there holds it back for two seconds at most.
- **Fast updates send black and white.** The controller takes the pixels
  last sent as the panel's state, and drives only pixels that differ
  from it. Sent greys, a black-and-white waveform shows an approximation
  that the controller then believes is right, and the cleanup skips those
  pixels as unchanged. Thresholded first, the cleanup's greys differ and
  are driven. (Driving every pixel instead, the controller's full mode,
  flashes on this panel even with GL16.)
- **Ghosting is counted per tile** (64 px square). When a tile has had too
  many quality updates, the next content update covering it is promoted to
  a flash, widened to whole tiles so that it clears every one it touched.
  A commit counts once, however many pieces it goes out in. Fast updates
  don't count; their cleanup does, once, or a black-and-white one does
  itself, having none. Switching apps flashes the whole
  screen anyway.
- **Nothing redraws by itself.** No blinking cursors, spinners or
  animations: each costs a refresh and power. Progress is shown in
  discrete steps.

### The system sheet

Apps get the entire screen; there is no always-visible bar. A clock on
e-ink would be wrong most of the time you looked at it, and many apps want
their last picture to stay up, through suspend too.

- It opens with **a swipe down that starts in the top 80 px** and travels at
  least 150 px. The strip is that wide because a finger coming off the bezel
  is first seen up to 64 px in. It's the only gesture the compositor reserves. A touch
  starting there is held back until it's clear what it is. A swipe is moving from the
  start, so a finger that has stayed within 35 px for 150 ms is the app's: it gets the
  touch so far and the rest as it comes, and a long press works there. A finger that
  moved and lifted without being the swipe is the app's all at once when it lifts, so a
  tap there works, a moment late. Every gesture that starts elsewhere goes straight to
  the app.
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
    **Bluetooth** on a board that has it (turns it on and off, filled while on),
    **settings** (a gear, which opens the settings app) and **power**. Holding Wi-Fi
    or Bluetooth opens its page in Settings, with the first page behind it;
  - the open apps, as a row of small tiles, five to a page: the app in front first, its
    tile saying "in front", then the rest by when they were last in front, each tile saying when (a time today,
    "yesterday", a day of the week, or a date). The launcher isn't there, as home has a
    button of its own. With nothing open, there's no row, and the sheet ends under the
    buttons. With more than five, arrows either
    side of the row, as tall as the tiles and with no border, turn the pages; the row
    keeps its place and its height however many there are.
- Tapping an open app's tile brings it to the front. Holding one offers **Close**,
  which asks the app to stop as going to the back does for an app that doesn't keep
  running there, and **Kill** for an app in a process of its own, which ends that
  process at once. Closing the app in front goes home; the sheet stays open, showing
  the apps still open.
- Power offers its choices in a dialog: reboot (arm, then reboot), power off
  (arm, then power off) and reboot to recovery (reboot without arming). It's a layer of its own, as the sheet is too short to
  hold it, and while it's up nothing else answers.
- Before leaving, the whole screen says what's happening and the panel is
  allowed to finish, since e-ink keeps its last picture with no power. If
  arming fails, it stays up rather than coming back in recovery.
- **Apps are opened from the launcher**, a full-screen app that's in front at
  boot and lists the others; the sheet's home button comes back to it, as one
  refresh of the whole screen once the launcher has painted. Those already open are
  switched between in the sheet too.
- **Folders in the launcher** hold apps that go together: Games has Snake, Minesweeper, 2048, Sudoku and Chess. Which apps
  are in which folder is a list in `src/apps/mod.rs`, with each folder's icon. A
  folder's tile is where the first of its apps would be. It opens as a tray along the bottom of the screen with the folder's name over
  its apps, and a tap anywhere else puts it away; opening an app from it does too.
- The power button always suspends immediately, whatever is on screen;
  holding it for a second offers the power menu, over whatever is on screen. On the Kindle 4 in
  recovery, on Amazon's kernel, whose button's driver tells dwindle only once the button has
  been held about 2.5 s, the menu takes that long. Held for very long, the hardware resets the
  device, however stuck it is.

### Kiosk mode

`kiosk APP` in the shell keeps one app in front until the next boot, or until `kiosk off`; only
the shell turns it on or off, and it isn't saved anywhere.

- The top edge's swipe doesn't open the sheet, so touches there go straight to the app. The
  app's own Home, Back and Open requests are ignored, opening a file in another app is refused,
  and so are `app NAME` and `screen sheet` from the shell.
- If the app stops, its page says it starts again by itself, with Reopen and no Home. It does
  after 1 s, then twice as long each time, at most a minute; a run of a minute or more starts
  the count again.
- The power button is unchanged: it suspends, and held offers the power menu. Anyone holding the
  Kindle can still power it off or reboot it into recovery; kiosk isn't physical security.
- `kiosk off` goes back to the launcher, as Home does.

### Suspend

By default a sleep screen covers everything, as most apps' last picture would soon
be out of date, like a clock. The compositor runs the suspend sequence as a sleep
step, with the app in front told `Phase::Sleeping` as it starts:

1. An app in front with something useful to show (`Asleep::Repaint`) has 500 ms to
   paint it; the sequence goes on once it has presented, or at the deadline. The
   sketch app takes its toolbar away like this, to leave just the drawing, a picture
   in a frame; the calendar, QR code, weather and Paper leave just the month, the code, the
   forecast and the page.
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
The calendar does this at midnight and the weather app hourly. A full wake hides the sleep screen and shows
everything with one full refresh, which also clears any change the picture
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

- Every frame an app presents names the keyboard its focused widget
  wants (its purpose), if any. When that changes, the compositor
  hands the keyboard's task a keyboard for the new purpose.
- Once the keyboard has painted, its layer is shown and the app is sent its
  insets. The app scrolls or shifts and presents that as a frame of its
  own. The two updates don't overlap, so the panel runs them side by side.
- When the field loses focus (a tap elsewhere, or the keyboard's hide key),
  the app is sent zero insets first. The keyboard's layer goes once the app
  has presented, so the app under it shows as it now is.
- The scroll containers bring the field to `SPACE_M` above the keyboard.
  The shift does the rest, up to the keyboard's height.
- The keyboard's keystrokes go to the app in front as key events; the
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
    pub key: Key,             // logical: the key's meaning
    pub text: Option<char>,   // the typed character, shift and accents applied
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

- Every source produces this one type. Key events go to the layer on top (the power menu
  or the sheet if one is open, otherwise the app), there to the focused widget first, then
  up through its ancestors, until one takes the key (apps have shortcuts). A widget returns
  `Ignored` for a key it has no use for, and a wrapper for a key aimed at it on the way up,
  so that the runtime gets what none of them took: see Focus.
- **On a Dwindle without a touchscreen, buttons are keys** (`src/ui/buttons.rs`), with the
  board saying which key code is which button. The arrow buttons are the arrow keys and
  the middle button is Enter, the page buttons are PageDown and PageUp, and Back is Escape. Home
  goes home and Menu opens or closes the sheet; the Keyboard button brings up the on-screen
  keyboard for the focused field: see The on-screen keyboard. `input::buttons_only()` says
  there's no touchscreen, for help that says "press" rather than "tap"; the host sets the
  flag, and passes the flag to app processes as `DWINDLE_BUTTONS`.
- **Holding Enter is a long press** on a widget inside a context menu (`context_menu`,
  `on_long_press`): the runtime holds Enter back until it goes up, as an ordinary press, or
  until a long press has passed, when the context menu gets `Event::Hold` and opens.
- **A list menu takes the arrows** while it's open (an icon button's, a context menu's):
  either way goes to the next or previous item, round from the last to the first, Enter
  chooses, and Back closes it. Opened from the keys, its first item is reached already. Any
  other key closes a menu and goes on.
- **The keyboard is coupled to fields only by a purpose hint**: text,
  number, email, URL, password, PIN, terminal or IPv4 address. It chooses the layout and
  never sees the text. A terminal's has a row more, in the same height: Esc, Tab, the
  arrows, and Ctrl and Alt, which latch as Shift does, for the next key or, tapped twice,
  until tapped again.
- **Layout is told how much the keyboard covers** (`LayoutCx::covered`), for a widget
  that would rather fit above it than be shifted into view, as a terminal's grid resizes.

### Focus

- **A tap moves focus only to widgets that want typing.** Buttons and
  checkboxes can take focus from the keyboard (Tab), but tapping them
  doesn't take it from a field; otherwise tapping a button beside the field
  would hide the keyboard and shift the app back. Tapping empty space blurs
  the field and hides the keyboard.
- Tab and Shift-Tab move in tree order.
- **The arrows move by direction** (`runtime/navigate.rs`), to the nearest focusable widget
  that way: one level with the focused widget, overlapping it across the way of travel,
  before one diagonally closer. With nothing focused, an arrow focuses the first widget on
  the screen, in reading order; with the ring hidden by a touch, an arrow shows the ring
  where focus is. A widget scrolled out of sight counts only in the scroll container that
  has focus, so going down a list goes on through the list. With nothing that way, focus
  comes round to the other end of its row or column (`navigate::round`), in the scroll
  container that has focus if there's one: from the last of a list to its first. Tabs go
  round the same way.
- **A board can hold the arrows** (`Widget::holds_arrows`): a game's, for its moves or its
  cursor. Focus that the arrows bring passes the board by until Enter, as a field waits for
  Enter to be typed into; then the board gets the arrows and Enter, until Back, which the
  board hears too (a game pauses) and which leaves focus on it with the ring showing. Focus
  that comes with a tap or `.autofocus()` holds the arrows at once, so a game's board,
  autofocused, plays from the start. `PaintCx::holds_arrows` says when to show a cursor:
  only once keys drive the board, or with no touchscreen.
- **The page keys turn a page** of the scroll container around the focus, by the step a
  swipe turns, or the screen's own pages: `turns(content, back, forward)` sends one of two
  messages for a page key nothing inside took (Calendar's months, Music's tracks, Paper's
  pages, Status's tabs). With nothing focused, or none that takes the key, they go to the first scroll
  container or `turns` on the screen that does, inner first. Focus that goes out of sight
  moves to the first widget on the new page, in that container.
- **Escape that nothing takes goes back.** An open tray puts itself away; an open dialog
  takes the key and does nothing, as the dialog's own buttons close the dialog. Otherwise a back arrow that
  does something (`Widget::back`: an icon button with `Icon::Back`, unless it's
  `.previous()`, for the month or page before) is pressed. With none,
  the key goes to the host as the system's Back, which for the sheet or the power menu
  closes that layer.
- The focus ring shows only when focus moved by keyboard, like CSS's
  `:focus-visible`, and goes at the next touch, or when the tree goes out of sight, while
  the focused widget keeps focus; with touch, a text field shows only its cursor.
- An open dialog keeps focus inside: a widget it opens over loses focus (so
  the keyboard goes) and gets it back when the dialog closes.
- `.autofocus()` on an element gives it focus when it first appears, as a tap would,
  unless it's behind an open dialog: a terminal's grid as its tab opens, a field there is
  to be typed into. Only as it appears: once left, it stays left.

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
    Task::future(async { Msg::Scanned(wifi::scan().await) })
}
```

- **State lives in the retained tree**, at the component's position, not in
  the parent. The component's struct is its props, rebuilt on every
  `view`; its `State` persists.
- **Identity** is the position in the tree, plus `.key(…)` in lists.
- **Lifecycle:** state is created and `mount` runs when the component first
  appears. When it leaves the tree, its state is dropped and its tasks are
  cancelled.
- **Outputs** go to the parent through callbacks (`on_pick` above);
  everything else stays inside. An app root's outputs go to the system as
  a `Request`: to open another app, say, or for the power menu.
- **Phases:** `Component::phase` is told when the tree is `Shown`, `Hidden`,
  `Sleeping`, `Waking`, `Covered` or `Uncovered` (the sheet or the power menu has
  opened over it), all the way down. A tree starts out shown.
- **Local re-render:** when a component's state changes, only its `view`
  runs again. A parent's render renders its components too.
- **Views are elements:** `view` returns an `Element<Msg>`, and every widget
  turns into one with `.into()` (or `.key(…)` in lists). Under the hood the
  runtime reconciles each new element tree against the retained one, by
  widget type and position or key, as React does with fibers.
- **External events** (Wi-Fi status, a followed setting) arrive as messages
  from a task waiting on `changes`, so `update` stays the only place state
  changes.
- **Widgets keep their own interaction state** (cursor, selection, scroll
  offset, pressed). A text field is controlled for its value only.
- **The app is the root component**, with nothing to emit.
- Callbacks are `fn` pointers in this sketch, which a message constructor
  like `Msg::Picked` fits.

### Widgets

Text (rich), linked text (rich, with links to tap), an image (decoded and dithered by `dwindle_ui::image`), button, icon button, app tile, checkbox, text field (single line), list
item (with an icon, if wanted, and on its own, without the rule under it), a card (a line round it, one of several of a kind), a list of facts (labels and values, closer together, or a value under its label at full width for one too long to sit beside it), tabs, icon, text area, slider, meter, a slim progress bar (in steps, so that it changes rarely, and seeking once where the finger lifts), chart (a line over bars), tail, page, row, column, grid, corner, expand, space, rule, scroll container
(paged; it can start part way down, go to a keyed element, and say where each turn leaves it), modal dialogs, a terminal's grid (in `dwindle-term`), a sketchpad (fingers drawing), a trackpad (fingers
moving a pointer on something else, which paints nothing as they do), and a picture.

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
  the content under it, plainest around a filled button.
- Nothing behind it answers. A tap outside does nothing: a dialog is answered
  with its buttons. A finger already down on something behind it when it
  opens gets a cancel when it lifts, so that press doesn't fire.

### Selection, the clipboard and context menus

- **Selecting:** fields and the text area can always be selected; `text`, `tail` and
  `fit_text` opt in with `.selectable()`. A long press takes a word, or all of it for
  `fit_text`, and handles adjust it. It's shown inverted, as grey wouldn't survive the
  fast updates a drag uses. A selectable `tail` holds still while there's a selection.
  With a keyboard, Shift and the arrows, Home and End select as they move, a word at a
  time with Ctrl or Alt.
- **Text too long for a field:** a finger sliding across it slides the text, to show
  the text past either edge, and leaves the cursor where it was; a tap puts the cursor
  where it lands, as the finger lifts. While it isn't being
  typed in, a field shows the start of its text. `.select_all_on_focus()` selects all of
  it on coming in, so that typing replaces it, and goes on showing the start, as an
  address bar does; a second tap puts the cursor down.
- **Context menus** are a surface of their own in the runtime, painted over the tree.
  `context_menu(child).item("Rename", Msg::Rename)` puts one on anything: a long press
  opens a list at the finger, and the widget inside goes on working otherwise. A touch off
  the list closes it and does nothing else. `on_long_press(child, msg)` sends `msg` at a
  long press in place of a list, the touch taken from the widget inside as for a menu. `icon_button(Icon::More).menu([...])` opens
  one when pressed, for actions with no room for a button each. It's not for text that can be selected,
  which has a long press of its own. A widget can open one itself with `cx.open_menu`:
  above the widget it's for if there's room, below if not, and always above the keyboard.
  Its choices come back as `Event::Menu`. Selection's menu is a strip of actions that
  lets other touches through: one on the same widget leaves it open, so a tap can put
  the cursor where Paste is to go, and the menu follows the cursor. One on anything
  else closes it and carries on.
- **Trays:** `tray(content, Some(over))` puts `over` along the bottom of the screen, on
  paper with a line along its top, as tall as it needs to be, as the keyboard is. While
  it's up nothing behind it answers, and a finger going down anywhere else sends the message
  `.on_dismiss(msg)` names. It belongs to the app, like a dialog: the app's state says
  whether one is up.
- **The clipboard** is held by the host, in memory, shared between trees and asked for
  by message. Secret fields can't be selected, only pasted into. The shell's
  `clipboard` reads and sets it, to paste from another machine.

### Pages

`page(id, content)` is one screenful of an app with several. Going to a page with
another id starts it afresh, its scroll positions and fields too, and shows it
with one full refresh of the screen. It's for going somewhere, as in the settings
app; changes within a page stay partial.

`tabs(labels, selected)` is a row of labels to go between pages that are all at
the same level. The app keeps which one is chosen and puts that tab's content in a
`page`, leaving the tabs outside so that they stay where they are. It acts as the
finger comes down and shows no press first: the full refresh that follows would
have to wait for that to reach the panel. It goes at the bottom of the screen, as
touches in the top 80 px are held back a moment in case they're the system sheet's swipe.

### Frames and damage

- **Whole frames, compared.** After an app message, a finished task or a
  focus change, the runtime lays out and paints the whole frame and
  compares it with the last one: the pixels that differ are the damage. It is as
  small as the visible change, whatever caused it, and no widget tracks
  the areas it invalidated. Content changes go out in 16 px tiles merged into
  rectangles.
- **Marked changes, repainted alone.** Widgets mark the areas whose change
  is feedback (a press, a keystroke) or motion (a drag, a stroke). When
  nothing but marked changes happened, only those areas are painted again
  and compared; a stroke costs as much as the stroke, not the screen. A
  widget that changes how it looks in an event either marks the change or
  asks for the whole frame (`invalidate`). One whose look follows its
  props rather than events, as a terminal's grid follows the program, can
  mark while it paints (`PaintCx::feedback`): that counts when the whole
  frame is painted, which new props make it.
- **Nothing marked, nothing painted.** An event that marks nothing and asks
  for no frame has changed nothing, so nothing is laid out, painted or
  compared for it. That's most events: a finger moving a little where
  it rests, a touch on text that's only read. A message to a component asks
  for the frame by itself, as its view runs again.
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

## Panels of other sizes

Everything is laid out in pixels of a 300 ppi screen 1072 wide: the theme, the widgets, the
apps, touch, and the host's layers. A panel with other pixels, like the Kindle basic 10th
generation's 600×800 at 167 ppi, gets a `Scale` (`dwindle_ui::geom`), the panel's width over
1072, from the board's panel width:

- **The painter** takes laid-out coordinates and draws in the surface's pixels. Rectangles map
  by their edges, so ones that meet still meet; thicknesses and radii are scaled, at least a
  pixel; `fill_dots` keeps its spacing in the surface's pixels, as it's a texture.
- **Text and icons** are laid out at their size and drawn at the scaled size, so glyphs are
  rasterised for the panel's pixels rather than shrunk.
- **Pictures**, like the sketchpad's drawing and the browser's images, are resampled as they're
  painted, each pixel from the same span of the picture however much is being painted.
- **The runtime** lays out at the laid-out size and paints frames the size of its layer's
  surface (`Ui::set_scale`); damage is in the frames' pixels.
- **The compositor** (`Compositor::with_scale`) takes layer areas, heights and touch points as
  laid out and keeps each layer's surface in the panel's pixels. `screen()` is laid out.
- **Touch** is mapped to the laid-out screen; remote touches, from VNC and `screen tap`, are in
  the panel's pixels and mapped back.

Screenshots and VNC show the panel's pixels.

## Drawing

- Our own rasterizer.
- **Surfaces are 8-bit grey**, like the framebuffer. Quantizing to the
  panel's levels happens at the end, depending on the update: 16 levels for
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

## Typography

- **Scripts:** Latin, Greek and Cyrillic.
- **Font classes, not fonts.** Apps choose a class (sans for the UI,
  monospace, icons) with a weight, a style and a size from the theme.
  Rich-text spans name classes too. That keeps the look consistent.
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
- **Fonts are embedded:** Ubuntu Light for sans and Hack for monospace, with
  bold and italic synthesized.
- **Monospace cells** (`Fonts::cell`, `Fonts::draw_cell`) draw a character in a grid
  cell from the glyph cache, without parley, for a terminal: a character Hack hasn't, the
  sans face draws if it has it.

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
- **Focus inside the border:** a control that has a border at rest, where focus only
  thickens the border, also gets a 3 px ink ring 4 px inside the thick border, since a
  600-pixel panel scales the two widths to a pixel or two apart. A control filled with ink
  gets a paper ring just inside instead, as an ink border doesn't show on it. A control with
  no border at rest gets neither: the border appearing is enough.
- No dark mode.

Widgets:
- **Button:** 3 px ink border on paper with ink text; primary buttons filled
  ink with paper text; pressed inverted; disabled in mid.
- **Checkbox:** a square with a 3 px border; checked is filled ink with a
  paper check mark from the icon font.
- **Text field:** a box with a 2 px border, 4 px while focused; a 3 px ink
  cursor that never blinks; inverted selection; placeholder in mid.
- **List item:** a full-width row at least 8 mm tall with a light
  separator; pressed inverted. Its detail is one line, or more if asked, for
  text that has to be seen whole, like a key's fingerprint.
- **Text** that changes in place can keep the height of all the lines it may
  take, so that nothing below it moves when it says less.

## The on-screen keyboard

- Full width, five rows of 96 px with 8 px gaps (528 px). QWERTY under a
  row of digits, so passphrases need no page switch.
- Shift capitalizes the next letter; a double tap (within 400 ms) is caps
  lock. `?123` switches to a page with every other ASCII symbol.
- **Layouts follow the purpose hint:** a keypad four keys wide for numbers
  (with `-`, `.` and `,`), for addresses (`/` in place of `-`, for a prefix
  length) and for PINs (digits only); `@` beside the space
  bar for email, `/` for URLs; passwords never capitalize. A terminal gets
  the text layout with a row more above it: Esc, Tab, Ctrl, Alt and the arrows.
- Keys invert with a Feedback update while held and send on release, so
  sliding off cancels. The gaps between keys count toward the nearest key.
  Backspace repeats while held: after 500 ms, then every 80 ms.
- A hide key puts the keyboard away; the field loses focus.
- A generic keyboard: no automatic capitals, autocorrect or suggestions.
- It's one widget, laying out and painting its own keys: a press changes one
  key's rectangle and nothing else, and the keyboard tracks each finger.
  It runs in a `Ui` whose root publishes the typed text, and gets a new
  root when the purpose changes.
- It appears when a widget with a purpose hint gets focus by a tap, by Tab or by
  `.autofocus()`. A field the arrows or a page key move focus to waits for Enter, so that
  passing over the field brings up nothing; meanwhile the arrows and Escape pass the field by, and
  Enter or a typed character starts typing. Only the simulator can say that a hardware
  keyboard is attached, which keeps the on-screen one away.
- **With buttons**, the board's keys go to the keyboard while the keyboard is up (keys typed over VNC
  still go to the app). The arrows highlight a key, from the middle of the keyboard at the
  first press, and Enter presses the key highlighted, as a tap does; Enter held repeats the key.
  PageUp is Backspace and PageDown the space bar. The highlight is drawn as focus is, and
  goes at a touch. Back puts the keyboard away and leaves focus on the field, with the ring
  showing; so does the Keyboard button, which with a field focused brings the keyboard up,
  and otherwise does nothing.
- Typed characters show in the field with a Feedback update, like every
  change the field marks, and are cleaned up once typing pauses.
- Landscape apps get no on-screen keyboard.

## Remote access

The screen can be seen and used over the network with VNC, if it's turned on in Settings,
with a password if it's been given one: main build only. It's a copy of the frames sent to the panel, kept up
only while the service is on, so it matches the panel, and a viewer costs the
panel nothing. Its pointer is one finger, so no pinching, and its keyboard goes to the app
in front, and text the viewer pastes goes on the clipboard, for anything to paste. It keeps
the system awake while connected, as an SSH session does. It can listen
only on the Kindle itself instead, to be reached through an SSH tunnel. A landscape app
turns the view and the pointer with it, for a client that can take a change of size. The
system's own layers come sideways over one, as they do on the device held that way.

## The simulator and tests

- **The simulator** is a Mac window showing the 1072×1448 screen, scaled.
  `DWINDLE_SIM_PANEL=600x800` gives it the Kindle basic 10th generation's panel instead.
  The mouse is one finger, and a modifier key adds a second. The Mac's
  keyboard types too; Ctrl-K says whether it counts as a hardware keyboard,
  which keeps the on-screen one away.
- **It behaves like the panel:**
  - each waveform's latency, as measured on the Kindle at 20 °C (about 185 ms
    for A2, 385 ms for DU, 650 ms for GL16 and GC16);
  - a visible flash for full refreshes;
  - fast updates shown in black and white until their cleanup.
- **A debug overlay outlines each update** with its kind.
- **Tests run natively on the Mac** for `dwindle-ui`, with assertions on damage
  ("toggling this checkbox damages only its rectangle").
