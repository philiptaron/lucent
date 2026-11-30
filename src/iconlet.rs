//! Client side of Canoe's experimental `xx-iconlet-v1`
//! (`protocols/xx-iconlet-v1.xml`, from Canoe's repository): a toplevel
//! whose icon on the desktop is its whole user interface. Lucent shows the
//! count of Missed Notifications with one.

#![allow(clippy::all, missing_docs, unreachable_pub)]

use smithay_client_toolkit::reexports::protocols::xdg::shell::client::*;
use wayland_client;
use wayland_client::protocol::*;

pub mod __interfaces {
    use smithay_client_toolkit::reexports::protocols::xdg::shell::client::__interfaces::*;
    use wayland_client::backend as wayland_backend;
    use wayland_client::protocol::__interfaces::*;
    wayland_scanner::generate_interfaces!("protocols/xx-iconlet-v1.xml");
}
use self::__interfaces::*;

wayland_scanner::generate_client_code!("protocols/xx-iconlet-v1.xml");
