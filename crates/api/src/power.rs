//! `dwindle:power`: staying awake, and being woken.

use std::future::Future;
use std::ops::BitOr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::client::{Handle, Pending, client};

pub const NAME: &str = "dwindle:power@0.1";
/// `(handle, name, needs) -> ()`, at once.
pub const HOLD: u16 = 0;
/// `(handle, needs) -> ()`, at once.
pub const SET_NEEDS: u16 = 1;
/// `(handle, name, delay, wakes, slack) -> bool`: when it's time, and whether it woke the
/// system, which the handle then keeps up.
pub const TIMER: u16 = 2;
/// `(handle, limit) -> ()`, at once.
pub const AT_MOST: u16 = 3;

/// What a hold asks of the controller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Needs {
    /// No sleeping when idle. The power button still works.
    pub awake: bool,
    /// No dimming the frontlight when idle.
    pub light: bool,
    /// Wi-Fi power saving off: replies in milliseconds instead of a
    /// beacon interval or two.
    pub low_latency: bool,
    /// No sleeping at all, not even for the power button.
    pub critical: bool,
}

impl Needs {
    pub const NOTHING: Needs = Needs { awake: false, light: false, low_latency: false, critical: false };
    pub const AWAKE: Needs = Needs { awake: true, ..Needs::NOTHING };
    pub const LIGHT: Needs = Needs { light: true, ..Needs::NOTHING };
    pub const LOW_LATENCY: Needs = Needs { low_latency: true, ..Needs::NOTHING };
    pub const CRITICAL: Needs = Needs { awake: true, critical: true, ..Needs::NOTHING };
}

impl BitOr for Needs {
    type Output = Needs;

    fn bitor(self, o: Needs) -> Needs {
        Needs {
            awake: self.awake || o.awake,
            light: self.light || o.light,
            low_latency: self.low_latency || o.low_latency,
            critical: self.critical || o.critical,
        }
    }
}

impl std::fmt::Display for Needs {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let names = [(self.critical, "critical"), (self.awake && !self.critical, "awake"), (self.light, "light"), (self.low_latency, "low-latency")];
        let names: Vec<&str> = names.iter().filter(|(on, _)| *on).map(|(_, n)| *n).collect();
        f.write_str(if names.is_empty() { "nothing" } else { "" })?;
        f.write_str(&names.join(" "))
    }
}

/// While this lives, the system gives this app what it needs.
#[must_use = "a hold is released as soon as it is dropped"]
pub struct Hold {
    handle: Handle,
    needs: Needs,
}

/// A hold that asks for nothing yet.
pub fn hold(name: impl Into<String>) -> Hold {
    let handle = client().handle();
    let made: Result<(), _> = client().call_now(NAME, HOLD, &(handle.id(), name.into(), Needs::NOTHING));
    if let Err(e) = made {
        panic!("holding: {e}");
    }
    Hold { handle, needs: Needs::NOTHING }
}

impl Hold {
    pub fn needs(&self) -> Needs {
        self.needs
    }

    pub fn set(&mut self, needs: Needs) {
        if needs != self.needs {
            self.needs = needs;
            let set: Result<(), _> = client().call_now(NAME, SET_NEEDS, &(self.handle.id(), needs));
            if let Err(e) = set {
                panic!("setting a hold: {e}");
            }
        }
    }

    fn with(mut self, needs: Needs) -> Hold {
        self.set(self.needs | needs);
        self
    }

    /// No sleeping when idle.
    pub fn awake(self) -> Hold {
        self.with(Needs::AWAKE)
    }

    /// No dimming the light when idle.
    pub fn light(self) -> Hold {
        self.with(Needs::LIGHT)
    }

    /// Wi-Fi power saving off.
    pub fn low_latency(self) -> Hold {
        self.with(Needs::LOW_LATENCY)
    }

    /// Released after `limit` even if still alive: a backstop for holds that could leak.
    pub fn at_most(self, limit: Duration) -> Hold {
        let set: Result<(), _> = client().call_now(NAME, AT_MOST, &(self.handle.id(), limit));
        if let Err(e) = set {
            panic!("limiting a hold: {e}");
        }
        self
    }
}

/// A named source of deadlines, lazy unless made to wake the system: a lazy one comes due
/// at the next wake.
pub struct Timer {
    name: String,
    wakes: bool,
    slack: Duration,
}

impl Timer {
    pub fn new(name: impl Into<String>) -> Timer {
        Timer { name: name.into(), wakes: false, slack: Duration::ZERO }
    }

    /// Wake the system for this timer.
    pub fn wakes(mut self) -> Timer {
        self.wakes = true;
        self
    }

    /// May fire up to `slack` late, to share a wake-up with other timers.
    pub fn within(mut self, slack: Duration) -> Timer {
        self.slack = slack;
        self
    }

    /// Set from now, not from when this is first waited on.
    pub fn after(&self, delay: Duration) -> Sleep {
        let handle = client().handle();
        let pending = client().call(NAME, TIMER, &(handle.id(), self.name.as_str(), delay, self.wakes, self.slack));
        Sleep { pending, handle: Some(handle) }
    }
}

/// A deadline to wait for. Dropping it cancels it.
pub struct Sleep {
    // In this order: nothing's let go of until the call's been cancelled.
    pending: Pending<bool>,
    handle: Option<Handle>,
}

impl Future for Sleep {
    type Output = Wake;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<Wake> {
        match Pin::new(&mut self.pending).poll(cx) {
            Poll::Ready(Ok(woke)) => {
                let handle = self.handle.take();
                Poll::Ready(Wake { hold: handle.filter(|_| woke) })
            }
            Poll::Ready(Err(e)) => panic!("a timer: {e}"),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// A timer came due. If it woke the system, this holds the system up until it's dropped.
#[must_use = "the system may go back to sleep as soon as this is dropped"]
pub struct Wake {
    hold: Option<Handle>,
}

impl Wake {
    /// Whether this woke the system and holds it up.
    pub fn holds(&self) -> bool {
        self.hold.is_some()
    }
}
