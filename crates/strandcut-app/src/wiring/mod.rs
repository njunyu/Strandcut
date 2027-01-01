//! Callback wiring, split by domain (engineering batch A).
//! Macros declared here (textual order) so child modules can use them.
use super::*;

mod home;
pub(crate) use home::*;
mod file;
pub(crate) use file::*;
mod p1;
pub(crate) use p1::*;
mod inspector;
pub(crate) use inspector::*;
mod transport;
pub(crate) use transport::*;
mod timeline;
pub(crate) use timeline::*;
mod ai;
pub(crate) use ai::*;
mod title;
pub(crate) use title::*;
mod settings;
pub(crate) use settings::*;

/// Wire every UI callback (split across domain modules).
pub(crate) fn wire_all(window: &MainWindow, state: &Shared) {
    wire_home(window, state);
    wire_file(window, state);
    wire_p1(window, state);
    wire_inspector(window, state);
    wire_transport(window, state);
    wire_timeline(window, state);
    wire_ai(window, state);
    wire_title(window, state);
    wire_settings(window, state);
}
