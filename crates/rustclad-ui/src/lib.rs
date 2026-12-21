//! The interface state and the desktop entry point. `State` holds the studio, the page (table editor, SQL editor, API, hosting), the selected table, the page of rows and the SQL results. `State::demo()` is an in-memory project with a `todos` table, used by the browser build. `run()` opens the first registered project (or the one named on the command line) in an Nrl window.
//!
//! `State::open` loads a registered project or the demo; `embed` draws the whole interface inside another Nrl app (Cascade native uses it for its Rustclad page).
//!
//! `run` opens a frameless window: `framed` puts Cascade's title bar (drag area and `window_controls`) above `view`. The web build and the page embedded in Cascade draw `view` alone.

mod theme;
mod views;
#[cfg(target_arch = "wasm32")]
mod web;

use nrl::geometry::Color;
use rustclad::Rows;
use rustclad_core::{Studio, TableInfo};
#[cfg(not(target_arch = "wasm32"))]
use theme::{MUTED, PANEL};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Tables,
    Sql,
    Api,
    Hosting,
}

pub struct State {
    pub studio: Studio,
    pub project: String,
    pub page: Page,
    pub tables: Vec<TableInfo>,
    pub selected: Option<String>,
    pub offset: usize,
    pub data: Option<Rows>,
    pub sql: String,
    pub results: Vec<Rows>,
    pub error: Option<String>,
    pub in_memory: bool,
}

pub const PAGE_ROWS: usize = 50;

impl State {
    pub fn new(studio: Studio, project: &str, in_memory: bool) -> State {
        let mut s = State {
            studio,
            project: project.into(),
            page: Page::Tables,
            tables: Vec::new(),
            selected: None,
            offset: 0,
            data: None,
            sql: String::new(),
            results: Vec::new(),
            error: None,
            in_memory,
        };
        s.refresh();
        s
    }

    pub fn demo() -> State {
        let mut studio = Studio::memory();
        let _ = studio.run("CREATE TABLE todos (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done INTEGER DEFAULT 0); INSERT INTO todos (title, done) VALUES ('Open Rustclad', 1), ('Create a table', 0), ('Call the REST API', 0);");
        State::new(studio, "demo (in memory)", true)
    }

    pub fn refresh(&mut self) {
        self.tables = self.studio.tables();
        if self.selected.as_ref().is_none_or(|n| !self.tables.iter().any(|t| &t.name == n)) {
            self.selected = self.tables.first().map(|t| t.name.clone());
            self.offset = 0;
        }
        self.load();
    }

    pub fn load(&mut self) {
        self.data = None;
        let Some(name) = self.selected.clone() else { return };
        match self.studio.page(&name, self.offset, PAGE_ROWS) {
            Ok(r) => self.data = Some(r),
            Err(e) => self.error = Some(e),
        }
    }

    pub fn select(&mut self, name: &str) {
        self.selected = Some(name.into());
        self.offset = 0;
        self.page = Page::Tables;
        self.error = None;
        self.load();
    }

    pub fn step(&mut self, forward: bool) {
        let total = self.selected_info().map_or(0, |t| t.rows.max(0) as usize);
        if forward && self.offset + PAGE_ROWS < total {
            self.offset += PAGE_ROWS;
        } else if !forward {
            self.offset = self.offset.saturating_sub(PAGE_ROWS);
        }
        self.load();
    }

    pub fn selected_info(&self) -> Option<&TableInfo> {
        let name = self.selected.as_ref()?;
        self.tables.iter().find(|t| &t.name == name)
    }

    pub fn run_sql(&mut self) {
        match self.studio.run(&self.sql.clone()) {
            Ok(r) => {
                self.results = r;
                self.error = None;
            }
            Err(e) => {
                self.results.clear();
                self.error = Some(e);
            }
        }
        self.refresh();
    }
}

pub fn embed<S: 'static>(s: &State, get: fn(&mut S) -> &mut State) -> nrl::ui::Div<S> {
    views::root(s, get)
}

pub fn view(s: &State) -> nrl::ui::Element<State> {
    views::root(s, |s| s).into()
}

#[cfg(not(target_arch = "wasm32"))]
fn framed(s: &State) -> nrl::ui::Element<State> {
    use nrl::widgets::{TRAFFIC_LIGHTS, window_controls, window_drag};
    let bar = nrl::ui::div::<State>()
        .row()
        .no_shrink()
        .align_items(nrl::layout::Align::Center)
        .height(nrl::layout::Length::Px(36.0))
        .padding(nrl::geometry::Edges { top: 0.0, right: 0.0, bottom: 0.0, left: 12.0 + TRAFFIC_LIGHTS })
        .child(nrl::ui::label("Rustclad", 13.0, Color::hex(MUTED)))
        .child(window_drag("rb:drag", 36.0))
        .child(window_controls(Color::hex(MUTED), Color::hex(PANEL)));
    nrl::ui::div::<State>()
        .column()
        .fill()
        .background(background())
        .child(bar)
        .child(nrl::ui::div::<State>().column().grow().child(view(s)))
        .into()
}

pub fn background() -> Color {
    Color::hex(theme::BG)
}

impl State {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn open(name: Option<&str>) -> Result<State, String> {
        use rustclad_core::project;
        let chosen = match name {
            Some(name) => Some(project::find(name)?),
            None => project::list().into_iter().next(),
        };
        match chosen {
            Some(p) => Ok(State::new(Studio::open(&p.path)?, &p.name, false)),
            None => Ok(State::demo()),
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn open(_: Option<&str>) -> Result<State, String> {
        Ok(State::demo())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn run() -> Result<(), String> {
    let state = State::open(std::env::args().nth(1).as_deref())?;
    let font = nrl::theme::font().ok_or("the bundled font did not load")?;
    let options = nrl::platform::WindowOptions {
        title: "Rustclad".into(),
        width: 1280,
        height: 800,
        background: background(),
        transparent: false,
    };
    nrl::platform::request(nrl::platform::WindowOp::Frameless);
    nrl::platform::run_with(options, font, state, framed, None::<fn(&mut State) -> bool>)
}
