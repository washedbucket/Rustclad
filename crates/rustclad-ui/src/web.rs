//! The WebAssembly entry point (`nrl_web_start`): mounts the interface on the demo project. The database lives in the tab.

use nrl::platform::web;

#[unsafe(no_mangle)]
pub extern "C" fn nrl_web_start() {
    let font = nrl::theme::font().expect("the bundled font");
    web::mount(font, crate::State::demo(), crate::view, None::<fn(&mut crate::State) -> bool>, crate::background());
}
