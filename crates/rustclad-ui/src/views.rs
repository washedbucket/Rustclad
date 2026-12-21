//! The screens, drawn with Nrl: sidebar with the table list, the table grid with paging, the SQL editor (Ctrl+Enter runs), the API cheat sheet for the selected table and the hosting page.

use crate::theme::*;
use crate::{PAGE_ROWS, Page, State};
use nrl::geometry::{Color, Edges};
use nrl::layout::{Align, Justify, Length};
use nrl::ui::{Div, Element, InputLook, button, div, label, textarea};
use rustclad::Rows;

pub type Lens<S> = fn(&mut S) -> &mut State;

fn text<S: 'static>(s: impl Into<String>, size: f32, color: u32) -> Element<S> {
    label(s, size, Color::hex(color))
}

fn pill<S: 'static>(caption: &str, get: Lens<S>, f: impl Fn(&mut State) + 'static) -> Div<S> {
    button(caption, move |o: &mut S| f(get(o)))
}

fn nav<S: 'static>(get: Lens<S>, key: &str, name: &str, on: bool, page: Page) -> Div<S> {
    let d = div()
        .key(key)
        .row()
        .align_items(Align::Center)
        .height(Length::Px(32.0))
        .padding(Edges::xy(12.0, 0.0))
        .radius(8.0)
        .hover_background(Color::hex(HOVER))
        .pointer()
        .child(text(name, 14.0, if on { ACCENT } else { MUTED }))
        .on_click(move |o: &mut S| get(o).page = page);
    if on { d.background(Color::hex(ACTIVE)) } else { d }
}

fn sidebar<S: 'static>(s: &State, get: Lens<S>) -> Div<S> {
    let mut list = div().column().gap(1.0).grow().key("rb:tables").scroll();
    for t in &s.tables {
        let name = t.name.clone();
        let on = s.page == Page::Tables && s.selected.as_deref() == Some(&t.name);
        let row = div()
            .key(&format!("rb:t:{}", t.name))
            .row()
            .align_items(Align::Center)
            .height(Length::Px(28.0))
            .padding(Edges::xy(12.0, 0.0))
            .radius(8.0)
            .hover_background(Color::hex(HOVER))
            .pointer()
            .child(text(t.name.clone(), 13.0, if on { ACCENT } else { MUTED }))
            .on_click(move |o: &mut S| get(o).select(&name));
        list = list.child(if on { row.background(Color::hex(ACTIVE)) } else { row });
    }
    div()
        .column()
        .width(Length::Px(236.0))
        .no_shrink()
        .background(Color::hex(PANEL))
        .padding(Edges::all(12.0))
        .gap(4.0)
        .child(
            div()
                .height(Length::Px(44.0))
                .justify(Justify::Center)
                .padding(Edges::xy(8.0, 0.0))
                .child(text("Rustclad", 18.0, ACCENT)),
        )
        .child(div().padding(Edges::xy(8.0, 6.0)).child(text(s.project.clone(), 12.0, MUTED)))
        .child(nav(get, "rb:n:tables", "Table editor", s.page == Page::Tables, Page::Tables))
        .child(nav(get, "rb:n:sql", "SQL editor", s.page == Page::Sql, Page::Sql))
        .child(nav(get, "rb:n:api", "API", s.page == Page::Api, Page::Api))
        .child(nav(get, "rb:n:host", "Hosting", s.page == Page::Hosting, Page::Hosting))
        .child(div().height(Length::Px(1.0)).margin(Edges::xy(0.0, 8.0)).background(Color::hex(LINE)))
        .child(list)
}

fn cell<S: 'static>(content: String, width: f32, color: u32, header: bool) -> Div<S> {
    let d = div()
        .width(Length::Px(width))
        .no_shrink()
        .padding(Edges::xy(12.0, 0.0))
        .justify(Justify::Center)
        .clip()
        .child(text(content, 13.0, color));
    if header { d.background(Color::hex(PANEL)) } else { d }
}

fn grid<S: 'static>(key: &str, r: &Rows) -> Div<S> {
    let width = 168.0;
    let mut head = div().row().height(Length::Px(34.0)).no_shrink();
    for c in &r.columns {
        head = head.child(cell(c.clone(), width, MUTED, true));
    }
    let mut body = div().column().grow().key(key).scroll().child(head);
    for row in &r.rows {
        let mut line = div()
            .row()
            .height(Length::Px(32.0))
            .no_shrink()
            .background(Color::hex(BG))
            .hover_background(Color::hex(PANEL));
        for v in row {
            let null = matches!(v, rustclad::Value::Null);
            let shown = if null { "NULL".to_string() } else { v.as_text() };
            line = line.child(cell(shown, width, if null { MUTED } else { TEXT }, false));
        }
        body = body.child(line);
    }
    if r.rows.is_empty() {
        body = body.child(div().padding(Edges::all(16.0)).child(text(
            if r.columns.is_empty() { r.tag.clone() } else { "No rows".into() },
            13.0,
            MUTED,
        )));
    }
    body
}

fn header<S: 'static>(title: &str, sub: String) -> Div<S> {
    div()
        .row()
        .align_items(Align::Center)
        .gap(12.0)
        .height(Length::Px(56.0))
        .padding(Edges::xy(20.0, 0.0))
        .no_shrink()
        .child(text(title, 16.0, ACCENT))
        .child(text(sub, 13.0, MUTED))
}

fn tables<S: 'static>(s: &State, get: Lens<S>) -> Div<S> {
    let Some(info) = s.selected_info() else {
        return div().column().grow().child(header("Table editor", String::new())).child(
            div().padding(Edges::all(24.0)).child(text("No tables yet. Create one in the SQL editor.", 14.0, MUTED)),
        );
    };
    let total = info.rows.max(0) as usize;
    let from = if total == 0 { 0 } else { s.offset + 1 };
    let to = (s.offset + PAGE_ROWS).min(total);
    let cols: Vec<String> = info
        .columns
        .iter()
        .map(|c| format!("{} {}{}", c.name, c.type_name, if c.primary { " pk" } else { "" }))
        .collect();
    let bar = div()
        .row()
        .align_items(Align::Center)
        .gap(8.0)
        .height(Length::Px(44.0))
        .padding(Edges::xy(20.0, 0.0))
        .no_shrink()
        .child(text(format!("{from}-{to} of {total}"), 13.0, MUTED))
        .child(div().grow())
        .child(pill("Previous", get, |s| s.step(false)))
        .child(pill("Next", get, |s| s.step(true)))
        .child(pill("Refresh", get, |s| s.refresh()));
    let body = match &s.data {
        Some(r) => grid("rb:rows", r),
        None => div().padding(Edges::all(24.0)).child(text(s.error.clone().unwrap_or_default(), 13.0, ERROR)),
    };
    div().column().grow().child(header(&info.name, cols.join("  ·  "))).child(body).child(bar)
}

fn sql<S: 'static>(s: &State, get: Lens<S>) -> Div<S> {
    let look = InputLook {
        background: Some(Color::hex(PANEL)),
        text: Color::hex(TEXT),
        placeholder: Color::hex(MUTED),
        border: Some(Color::hex(LINE)),
        focus: Some(Color::hex(ACCENT)),
        radius: 10.0,
    };
    let editor = textarea("rb:sql", &s.sql, 8, move |o: &mut S, v| get(o).sql = v)
        .placeholder("select * from todos;")
        .look(look)
        .text_size(14.0)
        .on_submit(move |o: &mut S, v| {
            let s = get(o);
            s.sql = v;
            s.run_sql();
        });
    let mut out = div().column().grow().gap(12.0);
    if let Some(e) = &s.error {
        out = out.child(div().padding(Edges::all(4.0)).child(text(e.clone(), 13.0, ERROR)));
    }
    for (i, r) in s.results.iter().enumerate() {
        if r.columns.is_empty() {
            out = out.child(text(r.tag.clone(), 13.0, MUTED));
        } else {
            out = out.child(
                div()
                    .height(Length::Px(260.0))
                    .no_shrink()
                    .radius(10.0)
                    .border(1.0, Color::hex(LINE))
                    .clip()
                    .child(grid(&format!("rb:res{i}"), r)),
            );
        }
    }
    div().column().grow().child(header("SQL editor", "Ctrl+Enter runs".into())).child(
        div()
            .column()
            .grow()
            .gap(12.0)
            .padding(Edges::all(20.0))
            .key("rb:sqlpage")
            .scroll()
            .child(editor)
            .child(div().row().child(pill("Run", get, |s| s.run_sql())))
            .child(out),
    )
}

fn api<S: 'static>(s: &State) -> Div<S> {
    let name = s.selected.clone().unwrap_or_else(|| "table".into());
    let lines = [
        "Start the API:  rustclad serve PROJECT 127.0.0.1:3000".to_string(),
        "Set RUSTCLAD_KEY to require an api key (header apikey or Authorization: Bearer).".to_string(),
        format!("GET    /rest/v1/{name}?limit=50&offset=0"),
        format!("GET    /rest/v1/{name}?id=eq.1"),
        format!("POST   /rest/v1/{name}        body: {{\"column\": \"value\"}}"),
        format!("PATCH  /rest/v1/{name}?id=eq.1   body: {{\"column\": \"value\"}}"),
        format!("DELETE /rest/v1/{name}?id=eq.1"),
        "POST   /sql                  body: {\"query\": \"select 1\"}".to_string(),
        "GET    /health".to_string(),
    ];
    let mut col = div().column().gap(8.0).padding(Edges::all(20.0));
    for l in lines {
        col = col.child(text(l, 13.0, TEXT));
    }
    div().column().grow().child(header("API", format!("table {name}"))).child(col)
}

fn hosting<S: 'static>() -> Div<S> {
    let lines = [
        "Docker:       docker run -p 3000:3000 -v rustclad:/data rustclad   (Deployment repository)",
        "From GitHub:  connect a repository in Deployment; it builds the Dockerfile and runs it.",
        "In a browser: open the WebAssembly build; the database lives in this tab.",
        "Binary:       rustclad serve PROJECT 0.0.0.0:3000 with RUSTCLAD_KEY set.",
    ];
    let mut col = div().column().gap(10.0).padding(Edges::all(20.0));
    for l in lines {
        col = col.child(text(l, 13.0, TEXT));
    }
    div().column().grow().child(header("Hosting", "self-host Rustclad".into())).child(col)
}

pub fn root<S: 'static>(s: &State, get: Lens<S>) -> Div<S> {
    let main = match s.page {
        Page::Tables => tables(s, get),
        Page::Sql => sql(s, get),
        Page::Api => api(s),
        Page::Hosting => hosting(),
    };
    div().fill().row().background(Color::hex(BG)).child(sidebar(s, get)).child(main)
}
