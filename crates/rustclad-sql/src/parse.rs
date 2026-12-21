//! The SQL syntax tree and its parser: one grammar taking the common forms of SQLite, MariaDB and PostgreSQL.

use crate::lex::{Token, tokenize};
use crate::value::Value;

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Lit(Value),
    Column(Option<String>, String),
    /// A column the executor has already found, by position in the row.
    Slot(usize),
    /// A 0-based parameter index.
    Param(usize),
    Neg(Box<Expr>),
    Not(Box<Expr>),
    Binary(Op, Box<Expr>, Box<Expr>),
    IsNull(Box<Expr>, bool),
    /// `a IS [NOT] b`: NULL-safe equality.
    Is(Box<Expr>, Box<Expr>, bool),
    Between(Box<Expr>, Box<Expr>, Box<Expr>, bool),
    InList(Box<Expr>, Vec<Expr>, bool),
    InSelect(Box<Expr>, Box<Select>, bool),
    Like {
        expr: Box<Expr>,
        pattern: Box<Expr>,
        negated: bool,
        insensitive: bool,
        glob: bool,
    },
    Case {
        operand: Option<Box<Expr>>,
        whens: Vec<(Expr, Expr)>,
        otherwise: Option<Box<Expr>>,
    },
    Cast(Box<Expr>, String),
    Func {
        name: String,
        args: Vec<Expr>,
        distinct: bool,
        star: bool,
    },
    Exists(Box<Select>, bool),
    Subquery(Box<Select>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Concat,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SelectItem {
    All,
    TableAll(String),
    Expr(Expr, Option<String>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum JoinKind {
    Inner,
    Left,
    Cross,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Table(String),
    Select(Box<Select>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TableRef {
    pub source: Source,
    pub alias: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Join {
    pub kind: JoinKind,
    pub table: TableRef,
    pub on: Option<Expr>,
    pub using: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Select {
    pub distinct: bool,
    pub items: Vec<SelectItem>,
    pub from: Option<TableRef>,
    pub joins: Vec<Join>,
    pub filter: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
    /// `UNION [ALL]`, `INTERSECT` and `EXCEPT` parts, applied left to right.
    pub compound: Vec<(Compound, Select)>,
    pub order_by: Vec<(Expr, bool)>,
    pub limit: Option<Expr>,
    pub offset: Option<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Compound {
    Union,
    UnionAll,
    Intersect,
    Except,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ForeignAction {
    NoAction,
    Cascade,
    SetNull,
    Restrict,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ForeignKey {
    pub columns: Vec<String>,
    pub table: String,
    pub targets: Vec<String>,
    pub on_delete: ForeignAction,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnDef {
    pub name: String,
    pub type_name: String,
    pub primary: bool,
    pub auto: bool,
    pub not_null: bool,
    pub unique: bool,
    pub default: Option<Expr>,
    pub check: Option<Expr>,
    pub references: Option<ForeignKey>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Conflict {
    Nothing,
    Update(Vec<(String, Expr)>, Option<Expr>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OrAction {
    Abort,
    Ignore,
    Replace,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InsertSource {
    Values(Vec<Vec<Expr>>),
    Select(Box<Select>),
    Defaults,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    /// `body` is the source between the outer parentheses, kept as the table's definition.
    CreateTable {
        name: String,
        if_not_exists: bool,
        columns: Vec<ColumnDef>,
        primary: Vec<String>,
        uniques: Vec<Vec<String>>,
        checks: Vec<Expr>,
        foreign: Vec<ForeignKey>,
        body: String,
    },
    DropTable {
        name: String,
        if_exists: bool,
    },
    CreateIndex {
        name: String,
        table: String,
        columns: Vec<String>,
        unique: bool,
        if_not_exists: bool,
    },
    DropIndex {
        name: String,
        if_exists: bool,
    },
    RenameTable {
        name: String,
        to: String,
    },
    AddColumn {
        table: String,
        column: ColumnDef,
        text: String,
    },
    Insert {
        table: String,
        columns: Vec<String>,
        source: InsertSource,
        or: OrAction,
        conflict: Option<(Vec<String>, Conflict)>,
        returning: Vec<SelectItem>,
    },
    Update {
        table: String,
        sets: Vec<(String, Expr)>,
        filter: Option<Expr>,
        returning: Vec<SelectItem>,
    },
    Delete {
        table: String,
        filter: Option<Expr>,
        returning: Vec<SelectItem>,
    },
    Select(Box<Select>),
    Begin,
    Commit,
    Rollback,
    /// `SET ...`, `PRAGMA ...` and other session settings: accepted and ignored.
    Setting(String),
    ShowTables,
    Explain(Box<Stmt>),
    Vacuum,
}

/// Parses every statement in `sql`; also returns how many parameters they use.
pub fn parse(sql: &str) -> Result<(Vec<Stmt>, usize), String> {
    let (tokens, spans) = tokenize(sql)?;
    let mut p = Parser { tokens, spans, sql: sql.to_string(), at: 0, params: 0, named: Vec::new() };
    let mut out = Vec::new();
    loop {
        while p.eat_sym(";") {}
        if p.at >= p.tokens.len() {
            break;
        }
        out.push(p.statement()?);
        if p.at < p.tokens.len() && !p.eat_sym(";") {
            return Err(format!("unexpected {} after the statement", p.describe()));
        }
    }
    Ok((out, p.params))
}

struct Parser {
    tokens: Vec<Token>,
    spans: Vec<(usize, usize)>,
    sql: String,
    at: usize,
    params: usize,
    named: Vec<String>,
}

/// Words that end an expression or cannot be an alias.
const RESERVED: [&str; 38] = [
    "from",
    "where",
    "group",
    "having",
    "order",
    "limit",
    "offset",
    "union",
    "intersect",
    "except",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "on",
    "using",
    "and",
    "or",
    "not",
    "as",
    "select",
    "values",
    "set",
    "returning",
    "when",
    "then",
    "else",
    "end",
    "is",
    "in",
    "like",
    "ilike",
    "between",
    "natural",
    "outer",
    "glob",
];

impl Parser {
    /// The source text of tokens `from..to`.
    fn text(&self, from: usize, to: usize) -> String {
        if to <= from {
            return String::new();
        }
        self.sql[self.spans[from].0..self.spans[to - 1].1].to_string()
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn describe(&self) -> String {
        match self.peek() {
            None => "end of input".into(),
            Some(Token::Word(w)) | Some(Token::Quoted(w)) => format!("{w:?}"),
            Some(Token::Sym(s)) => format!("'{s}'"),
            Some(t) => format!("{t:?}"),
        }
    }

    fn word_at(&self, k: usize) -> Option<String> {
        match self.tokens.get(self.at + k) {
            Some(Token::Word(w)) => Some(w.to_ascii_lowercase()),
            _ => None,
        }
    }

    fn is(&self, word: &str) -> bool {
        self.word_at(0).as_deref() == Some(word)
    }

    fn eat(&mut self, word: &str) -> bool {
        let yes = self.is(word);
        if yes {
            self.at += 1;
        }
        yes
    }

    fn eat_all(&mut self, words: &[&str]) -> bool {
        if words.iter().enumerate().all(|(k, w)| self.word_at(k).as_deref() == Some(*w)) {
            self.at += words.len();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, word: &str) -> Result<(), String> {
        if self.eat(word) {
            Ok(())
        } else {
            Err(format!("expected {} but found {}", word.to_uppercase(), self.describe()))
        }
    }

    fn is_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Token::Sym(t)) if *t == s)
    }

    fn eat_sym(&mut self, s: &str) -> bool {
        let yes = self.is_sym(s);
        if yes {
            self.at += 1;
        }
        yes
    }

    fn expect_sym(&mut self, s: &str) -> Result<(), String> {
        if self.eat_sym(s) { Ok(()) } else { Err(format!("expected '{s}' but found {}", self.describe())) }
    }

    fn ident(&mut self) -> Result<String, String> {
        match self.peek().cloned() {
            Some(Token::Word(w)) | Some(Token::Quoted(w)) => {
                self.at += 1;
                Ok(w)
            }
            Some(Token::Str(s)) => {
                self.at += 1;
                Ok(s)
            }
            _ => Err(format!("expected a name but found {}", self.describe())),
        }
    }

    /// A possibly schema-qualified name; the schema is dropped (one database per file).
    fn object(&mut self) -> Result<String, String> {
        let mut name = self.ident()?;
        while self.eat_sym(".") {
            name = self.ident()?;
        }
        Ok(name)
    }

    fn names(&mut self) -> Result<Vec<String>, String> {
        self.expect_sym("(")?;
        let mut out = vec![self.ident()?];
        // Index columns may carry a direction or collation; they are ascending and binary here.
        let skip = |p: &mut Parser| while p.eat("asc") || p.eat("desc") || (p.eat("collate") && p.ident().is_ok()) {};
        skip(self);
        while self.eat_sym(",") {
            out.push(self.ident()?);
            skip(self);
        }
        self.expect_sym(")")?;
        Ok(out)
    }

    fn if_not_exists(&mut self) -> bool {
        self.eat_all(&["if", "not", "exists"])
    }

    fn statement(&mut self) -> Result<Stmt, String> {
        let w = self.word_at(0).unwrap_or_default();
        match w.as_str() {
            "select" | "with" | "values" => Ok(Stmt::Select(Box::new(self.select()?))),
            "insert" | "replace" => self.insert(),
            "update" => self.update(),
            "delete" => self.delete(),
            "create" => self.create(),
            "drop" => self.drop_(),
            "alter" => self.alter(),
            "begin" | "start" => {
                // MariaDB inline secondary index: `KEY name (cols)`; indexes are made with CREATE INDEX here.
                self.at += 1;
                while self.eat("transaction")
                    || self.eat("work")
                    || self.eat("deferred")
                    || self.eat("immediate")
                    || self.eat("exclusive")
                {}
                Ok(Stmt::Begin)
            }
            "commit" | "end" => {
                self.at += 1;
                while self.eat("transaction") || self.eat("work") {}
                Ok(Stmt::Commit)
            }
            "rollback" | "abort" => {
                self.at += 1;
                while self.eat("transaction") || self.eat("work") {}
                Ok(Stmt::Rollback)
            }
            "explain" => {
                self.at += 1;
                while self.eat("query") || self.eat("plan") || self.eat("analyze") {}
                Ok(Stmt::Explain(Box::new(self.statement()?)))
            }
            "vacuum" => {
                self.at += 1;
                Ok(Stmt::Vacuum)
            }
            "show" if self.word_at(1).as_deref() == Some("tables") => {
                self.at += 2;
                Ok(Stmt::ShowTables)
            }
            "set" | "pragma" | "show" | "use" | "reset" | "discard" | "listen" | "unlisten" => {
                let start = self.at;
                // MariaDB table options and SQLite's WITHOUT ROWID / STRICT.
                while self.at < self.tokens.len() && !self.is_sym(";") {
                    self.at += 1;
                }
                Ok(Stmt::Setting(format!("{w} ({} tokens)", self.at - start)))
            }
            _ => Err(format!("unknown statement starting with {}", self.describe())),
        }
    }

    fn create(&mut self) -> Result<Stmt, String> {
        self.expect("create")?;
        let unique = self.eat("unique");
        if self.eat("index") {
            let if_not_exists = self.if_not_exists();
            let name = self.object()?;
            self.expect("on")?;
            let table = self.object()?;
            if self.eat("using") {
                self.ident()?;
            }
            let columns = self.names()?;
            return Ok(Stmt::CreateIndex { name, table, columns, unique, if_not_exists });
        }
        if unique {
            return Err("expected INDEX after CREATE UNIQUE".into());
        }
        while self.eat("temp") || self.eat("temporary") || self.eat("unlogged") {}
        self.expect("table")?;
        let if_not_exists = self.if_not_exists();
        let name = self.object()?;
        if self.is("as") {
            return Err("CREATE TABLE ... AS SELECT is not supported".into());
        }
        self.expect_sym("(")?;
        let body_start = self.at;
        let (mut columns, mut primary, mut uniques, mut checks, mut foreign) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        loop {
            if self.eat("constraint") {
                self.ident()?;
            }
            if self.eat_all(&["primary", "key"]) {
                primary = self.names()?;
            } else if self.eat("unique") {
                self.eat("key");
                uniques.push(self.names()?);
            } else if self.eat("check") {
                self.expect_sym("(")?;
                checks.push(self.expr()?);
                self.expect_sym(")")?;
            } else if self.eat_all(&["foreign", "key"]) {
                let cols = self.names()?;
                foreign.push(self.references(cols)?);
            } else if self.is("key") || self.is("index") {
                self.at += 1;
                if !self.is_sym("(") {
                    self.ident()?;
                }
                self.names()?;
            } else {
                columns.push(self.column()?);
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        let body = self.text(body_start, self.at);
        self.expect_sym(")")?;
        while self.at < self.tokens.len() && !self.is_sym(";") {
            self.at += 1;
        }
        Ok(Stmt::CreateTable { name, if_not_exists, columns, primary, uniques, checks, foreign, body })
    }

    fn references(&mut self, columns: Vec<String>) -> Result<ForeignKey, String> {
        self.expect("references")?;
        let table = self.object()?;
        let targets = if self.is_sym("(") { self.names()? } else { Vec::new() };
        let mut on_delete = ForeignAction::NoAction;
        loop {
            if self.eat_all(&["on", "delete"]) {
                on_delete = self.foreign_action()?;
            } else if self.eat_all(&["on", "update"]) {
                self.foreign_action()?;
            } else if self.eat("deferrable")
                || self.eat_all(&["not", "deferrable"])
                || self.eat_all(&["initially", "deferred"])
                || self.eat_all(&["initially", "immediate"])
                || self.eat("match")
            {
                if matches!(self.word_at(0).as_deref(), Some("full" | "simple" | "partial")) {
                    self.at += 1;
                }
            } else {
                break;
            }
        }
        Ok(ForeignKey { columns, table, targets, on_delete })
    }

    #[allow(clippy::if_same_then_else)]
    fn foreign_action(&mut self) -> Result<ForeignAction, String> {
        Ok(if self.eat("cascade") {
            ForeignAction::Cascade
        } else if self.eat_all(&["set", "null"]) {
            ForeignAction::SetNull
        } else if self.eat_all(&["set", "default"]) {
            ForeignAction::SetNull
        } else if self.eat("restrict") {
            ForeignAction::Restrict
        } else if self.eat_all(&["no", "action"]) {
            ForeignAction::NoAction
        } else {
            return Err(format!("unknown foreign key action {}", self.describe()));
        })
    }

    fn type_name(&mut self) -> Result<String, String> {
        let mut words = Vec::new();
        while let Some(w) = self.word_at(0) {
            if matches!(
                w.as_str(),
                "primary"
                    | "not"
                    | "null"
                    | "unique"
                    | "default"
                    | "check"
                    | "references"
                    | "constraint"
                    | "collate"
                    | "auto_increment"
                    | "autoincrement"
                    | "generated"
                    | "unsigned"
                    | "signed"
                    | "comment"
                    | "on"
                    | "as"
                    | "asc"
                    | "desc"
            ) || RESERVED.contains(&w.as_str())
            {
                break;
            }
            words.push(self.ident()?);
        }
        let mut t = words.join(" ");
        if self.eat_sym("(") {
            let start = self.at;
            while !self.eat_sym(")") {
                if self.at >= self.tokens.len() {
                    return Err("unterminated type".into());
                }
                self.at += 1;
            }
            t.push_str(&format!("({})", self.at - start - 1));
        }
        // PostgreSQL arrays (`int[]`) lex as an empty bracket-quoted name; they are stored as text.
        while matches!(self.peek(), Some(Token::Quoted(s)) if s.is_empty()) {
            self.at += 1;
            t.push_str("[]");
        }
        Ok(t)
    }

    fn column(&mut self) -> Result<ColumnDef, String> {
        let name = self.ident()?;
        let type_name = self.type_name()?;
        let upper = type_name.to_ascii_uppercase();
        let mut c = ColumnDef {
            name,
            auto: upper.contains("SERIAL"),
            type_name,
            primary: false,
            not_null: false,
            unique: false,
            default: None,
            check: None,
            references: None,
        };
        loop {
            if self.eat("constraint") {
                self.ident()?;
            } else if self.eat_all(&["primary", "key"]) {
                c.primary = true;
                while self.eat("asc") || self.eat("desc") {}
            } else if self.eat_all(&["not", "null"]) {
                c.not_null = true;
            } else if self.eat("null") || self.eat("unsigned") || self.eat("signed") {
            } else if self.eat("unique") {
                self.eat("key");
                c.unique = true;
            } else if self.eat("autoincrement") || self.eat("auto_increment") {
                c.auto = true;
            } else if self.eat("generated") {
                // GENERATED { ALWAYS | BY DEFAULT } AS IDENTITY
                while self.eat("always") || self.eat("by") || self.eat("default") || self.eat("as") {}
                self.expect("identity")?;
                c.auto = true;
            } else if self.eat("default") {
                c.default = Some(if self.eat_sym("(") {
                    let e = self.expr()?;
                    self.expect_sym(")")?;
                    e
                } else {
                    self.unary()?
                });
            } else if self.eat("check") {
                self.expect_sym("(")?;
                c.check = Some(self.expr()?);
                self.expect_sym(")")?;
            } else if self.is("references") {
                c.references = Some(self.references(vec![c.name.clone()])?);
            } else if self.eat("collate") || self.eat("comment") {
                self.at += 1;
            } else if self.eat_all(&["on", "update"]) {
                self.unary()?;
            } else {
                break;
            }
        }
        Ok(c)
    }

    fn drop_(&mut self) -> Result<Stmt, String> {
        self.expect("drop")?;
        let index = if self.eat("index") {
            true
        } else {
            self.expect("table")?;
            false
        };
        let if_exists = self.eat_all(&["if", "exists"]);
        let name = self.object()?;
        if !index {
            while self.eat("cascade") || self.eat("restrict") {}
        } else if self.eat("on") {
            self.object()?;
        }
        Ok(if index { Stmt::DropIndex { name, if_exists } } else { Stmt::DropTable { name, if_exists } })
    }

    fn alter(&mut self) -> Result<Stmt, String> {
        self.expect("alter")?;
        self.expect("table")?;
        let table = self.object()?;
        if self.eat("rename") {
            self.eat("to");
            let to = self.object()?;
            return Ok(Stmt::RenameTable { name: table, to });
        }
        self.expect("add")?;
        self.eat("column");
        self.if_not_exists();
        let start = self.at;
        let column = self.column()?;
        let text = self.text(start, self.at);
        Ok(Stmt::AddColumn { table, column, text })
    }

    fn insert(&mut self) -> Result<Stmt, String> {
        let mut or = OrAction::Abort;
        if self.eat("replace") {
            or = OrAction::Replace;
        } else {
            self.expect("insert")?;
            if self.eat("or") {
                or = match self.ident()?.to_ascii_lowercase().as_str() {
                    "replace" => OrAction::Replace,
                    "ignore" => OrAction::Ignore,
                    _ => OrAction::Abort,
                };
            } else if self.eat("ignore") {
                or = OrAction::Ignore;
            }
        }
        self.eat("into");
        let table = self.object()?;
        if self.eat("as") {
            self.ident()?;
        }
        let columns = if self.is_sym("(")
            && !matches!(self.tokens.get(self.at + 1), Some(Token::Word(w)) if w.eq_ignore_ascii_case("select") || w.eq_ignore_ascii_case("with"))
        {
            self.names()?
        } else {
            Vec::new()
        };
        let source = if self.eat_all(&["default", "values"]) {
            InsertSource::Defaults
        } else if self.eat("values") || self.eat("value") {
            let mut rows = Vec::new();
            loop {
                self.expect_sym("(")?;
                rows.push(self.exprs()?);
                self.expect_sym(")")?;
                if !self.eat_sym(",") {
                    break;
                }
            }
            InsertSource::Values(rows)
        } else if self.eat("set") {
            // MariaDB: INSERT INTO t SET a = 1, b = 2
            let sets = self.assignments()?;
            let (cols, vals): (Vec<_>, Vec<_>) = sets.into_iter().unzip();
            return self.insert_tail(table, cols, InsertSource::Values(vec![vals]), or);
        } else {
            InsertSource::Select(Box::new(self.select()?))
        };
        self.insert_tail(table, columns, source, or)
    }

    fn insert_tail(
        &mut self,
        table: String,
        columns: Vec<String>,
        source: InsertSource,
        or: OrAction,
    ) -> Result<Stmt, String> {
        let mut conflict = None;
        if self.eat_all(&["on", "conflict"]) {
            let target = if self.is_sym("(") { self.names()? } else { Vec::new() };
            if self.eat_all(&["on", "constraint"]) {
                self.ident()?;
            }
            self.expect("do")?;
            conflict = Some((
                target,
                if self.eat("nothing") {
                    Conflict::Nothing
                } else {
                    self.expect("update")?;
                    self.expect("set")?;
                    let sets = self.assignments()?;
                    let filter = if self.eat("where") { Some(self.expr()?) } else { None };
                    Conflict::Update(sets, filter)
                },
            ));
        } else if self.eat_all(&["on", "duplicate", "key", "update"]) {
            conflict = Some((Vec::new(), Conflict::Update(self.assignments()?, None)));
        }
        let returning = self.returning()?;
        Ok(Stmt::Insert { table, columns, source, or, conflict, returning })
    }

    fn assignments(&mut self) -> Result<Vec<(String, Expr)>, String> {
        let mut out = Vec::new();
        loop {
            let mut name = self.ident()?;
            while self.eat_sym(".") {
                name = self.ident()?;
            }
            self.expect_sym("=")?;
            out.push((name, self.expr()?));
            if !self.eat_sym(",") {
                return Ok(out);
            }
        }
    }

    fn returning(&mut self) -> Result<Vec<SelectItem>, String> {
        if self.eat("returning") { self.items() } else { Ok(Vec::new()) }
    }

    fn update(&mut self) -> Result<Stmt, String> {
        self.expect("update")?;
        if self.eat("or") {
            self.ident()?;
        }
        let table = self.object()?;
        self.expect("set")?;
        let sets = self.assignments()?;
        let filter = if self.eat("where") { Some(self.expr()?) } else { None };
        let returning = self.returning()?;
        Ok(Stmt::Update { table, sets, filter, returning })
    }

    fn delete(&mut self) -> Result<Stmt, String> {
        self.expect("delete")?;
        self.expect("from")?;
        let table = self.object()?;
        let filter = if self.eat("where") { Some(self.expr()?) } else { None };
        let returning = self.returning()?;
        Ok(Stmt::Delete { table, filter, returning })
    }

    fn items(&mut self) -> Result<Vec<SelectItem>, String> {
        let mut out = Vec::new();
        loop {
            if self.eat_sym("*") {
                out.push(SelectItem::All);
            } else if matches!(self.peek(), Some(Token::Word(_) | Token::Quoted(_)))
                && matches!(self.tokens.get(self.at + 1), Some(Token::Sym(".")))
                && matches!(self.tokens.get(self.at + 2), Some(Token::Sym("*")))
            {
                let t = self.ident()?;
                self.at += 2;
                out.push(SelectItem::TableAll(t));
            } else {
                let e = self.expr()?;
                let alias = self.alias()?;
                out.push(SelectItem::Expr(e, alias));
            }
            if !self.eat_sym(",") {
                return Ok(out);
            }
        }
    }

    fn alias(&mut self) -> Result<Option<String>, String> {
        if self.eat("as") {
            return self.ident().map(Some);
        }
        match self.peek() {
            Some(Token::Quoted(_)) => self.ident().map(Some),
            Some(Token::Word(w)) if !RESERVED.contains(&w.to_ascii_lowercase().as_str()) => self.ident().map(Some),
            _ => Ok(None),
        }
    }

    fn select(&mut self) -> Result<Select, String> {
        // `WITH` common table expressions are not supported yet; say so plainly.
        if self.is("with") {
            return Err("WITH (common table expressions) is not supported".into());
        }
        let mut s = self.select_core()?;
        loop {
            let kind = if self.eat_all(&["union", "all"]) {
                Compound::UnionAll
            } else if self.eat("union") {
                Compound::Union
            } else if self.eat("intersect") {
                Compound::Intersect
            } else if self.eat("except") {
                Compound::Except
            } else {
                break;
            };
            let part = self.select_core()?;
            s.compound.push((kind, part));
        }
        if self.eat_all(&["order", "by"]) {
            loop {
                let e = self.expr()?;
                let desc = if self.eat("desc") {
                    true
                } else {
                    self.eat("asc");
                    false
                };
                if self.eat("nulls") {
                    self.ident()?;
                }
                s.order_by.push((e, desc));
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        if self.eat("limit") {
            let first = self.expr()?;
            if self.eat_sym(",") {
                // MariaDB: LIMIT offset, count
                s.offset = Some(first);
                s.limit = Some(self.expr()?);
            } else {
                s.limit = Some(first);
            }
        }
        if self.eat("offset") {
            s.offset = Some(self.expr()?);
            while self.eat("row") || self.eat("rows") {}
        }
        if self.eat("fetch") {
            // FETCH FIRST n ROWS ONLY
            while self.eat("first") || self.eat("next") {}
            s.limit = Some(self.expr()?);
            while self.eat("row") || self.eat("rows") || self.eat("only") {}
        }
        if self.eat("for") {
            // FOR UPDATE / FOR SHARE: one writer at a time already.
            while self.eat("update") || self.eat("share") || self.eat("nowait") {}
        }
        Ok(s)
    }

    fn select_core(&mut self) -> Result<Select, String> {
        let mut s = Select {
            distinct: false,
            items: Vec::new(),
            from: None,
            joins: Vec::new(),
            filter: None,
            group_by: Vec::new(),
            having: None,
            compound: Vec::new(),
            order_by: Vec::new(),
            limit: None,
            offset: None,
        };
        if self.eat("values") {
            // VALUES (..), (..) as a select of literal rows, joined with UNION ALL.
            let mut first = true;
            loop {
                self.expect_sym("(")?;
                let row = self.exprs()?;
                self.expect_sym(")")?;
                let items = row
                    .into_iter()
                    .enumerate()
                    .map(|(i, e)| SelectItem::Expr(e, Some(format!("column{}", i + 1))))
                    .collect();
                if first {
                    s.items = items;
                    first = false;
                } else {
                    let mut part = s.clone();
                    part.compound.clear();
                    part.items = items;
                    s.compound.push((Compound::UnionAll, part));
                }
                if !self.eat_sym(",") {
                    return Ok(s);
                }
            }
        }
        if self.eat_sym("(") {
            let inner = self.select()?;
            self.expect_sym(")")?;
            return Ok(inner);
        }
        self.expect("select")?;
        if self.eat("distinct") {
            s.distinct = true;
        } else {
            self.eat("all");
        }
        s.items = self.items()?;
        if self.eat("from") {
            s.from = Some(self.table_ref()?);
            loop {
                let kind = if self.eat_sym(",") || self.eat_all(&["cross", "join"]) {
                    JoinKind::Cross
                } else if self.eat("join") || self.eat_all(&["inner", "join"]) {
                    JoinKind::Inner
                } else if self.eat_all(&["left", "join"]) || self.eat_all(&["left", "outer", "join"]) {
                    JoinKind::Left
                } else if self.is("right") || self.is("full") {
                    return Err("RIGHT and FULL joins are not supported; swap the tables and use LEFT JOIN".into());
                } else {
                    break;
                };
                let table = self.table_ref()?;
                let (mut on, mut using) = (None, Vec::new());
                if kind != JoinKind::Cross || self.is("on") {
                    if self.eat("on") {
                        on = Some(self.expr()?);
                    } else if self.eat("using") {
                        using = self.names()?;
                    }
                }
                let kind = if kind == JoinKind::Cross && on.is_some() { JoinKind::Inner } else { kind };
                s.joins.push(Join { kind, table, on, using });
            }
        }
        if self.eat("where") {
            s.filter = Some(self.expr()?);
        }
        if self.eat_all(&["group", "by"]) {
            s.group_by = self.exprs()?;
        }
        if self.eat("having") {
            s.having = Some(self.expr()?);
        }
        Ok(s)
    }

    fn table_ref(&mut self) -> Result<TableRef, String> {
        let source = if self.eat_sym("(") {
            let s = self.select()?;
            self.expect_sym(")")?;
            Source::Select(Box::new(s))
        } else {
            Source::Table(self.object()?)
        };
        let alias = self.alias()?;
        Ok(TableRef { source, alias })
    }

    fn exprs(&mut self) -> Result<Vec<Expr>, String> {
        let mut out = vec![self.expr()?];
        while self.eat_sym(",") {
            out.push(self.expr()?);
        }
        Ok(out)
    }

    pub fn expr(&mut self) -> Result<Expr, String> {
        self.or()
    }

    fn or(&mut self) -> Result<Expr, String> {
        let mut e = self.and()?;
        while self.eat("or") {
            e = Expr::Binary(Op::Or, Box::new(e), Box::new(self.and()?));
        }
        Ok(e)
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut e = self.not()?;
        while self.eat("and") {
            e = Expr::Binary(Op::And, Box::new(e), Box::new(self.not()?));
        }
        Ok(e)
    }

    fn not(&mut self) -> Result<Expr, String> {
        if self.eat("not") {
            return Ok(Expr::Not(Box::new(self.not()?)));
        }
        self.comparison()
    }

    fn comparison(&mut self) -> Result<Expr, String> {
        let mut e = self.additive()?;
        loop {
            let op = match self.peek() {
                Some(Token::Sym("=" | "==")) => Op::Eq,
                Some(Token::Sym("<>" | "!=")) => Op::Ne,
                Some(Token::Sym("<")) => Op::Lt,
                Some(Token::Sym("<=")) => Op::Le,
                Some(Token::Sym(">")) => Op::Gt,
                Some(Token::Sym(">=")) => Op::Ge,
                _ => {
                    if self.eat("is") {
                        let negated = self.eat("not");
                        if self.eat("null") {
                            e = Expr::IsNull(Box::new(e), negated);
                        } else {
                            if self.eat("distinct") {
                                self.expect("from")?;
                                e = Expr::Is(Box::new(e), Box::new(self.additive()?), !negated);
                            } else {
                                e = Expr::Is(Box::new(e), Box::new(self.additive()?), negated);
                            }
                        }
                        continue;
                    }
                    if self.eat("isnull") {
                        e = Expr::IsNull(Box::new(e), false);
                        continue;
                    }
                    if self.eat("notnull") {
                        e = Expr::IsNull(Box::new(e), true);
                        continue;
                    }
                    let negated = self.is("not")
                        && matches!(self.word_at(1).as_deref(), Some("in" | "like" | "ilike" | "between" | "glob"));
                    if negated {
                        self.at += 1;
                    }
                    if self.eat("in") {
                        self.expect_sym("(")?;
                        if self.is("select") || self.is("values") {
                            let s = self.select()?;
                            self.expect_sym(")")?;
                            e = Expr::InSelect(Box::new(e), Box::new(s), negated);
                        } else {
                            let list = if self.is_sym(")") { Vec::new() } else { self.exprs()? };
                            self.expect_sym(")")?;
                            e = Expr::InList(Box::new(e), list, negated);
                        }
                        continue;
                    }
                    let like = if self.eat("like") {
                        Some((false, false))
                    } else if self.eat("ilike") {
                        Some((true, false))
                    } else if self.eat("glob") {
                        Some((false, true))
                    } else {
                        None
                    };
                    if let Some((insensitive, glob)) = like {
                        let pattern = self.additive()?;
                        if self.eat("escape") {
                            self.additive()?;
                        }
                        e = Expr::Like { expr: Box::new(e), pattern: Box::new(pattern), negated, insensitive, glob };
                        continue;
                    }
                    if self.eat("between") {
                        let lo = self.additive()?;
                        self.expect("and")?;
                        let hi = self.additive()?;
                        e = Expr::Between(Box::new(e), Box::new(lo), Box::new(hi), negated);
                        continue;
                    }
                    return Ok(e);
                }
            };
            self.at += 1;
            e = Expr::Binary(op, Box::new(e), Box::new(self.additive()?));
        }
    }

    fn additive(&mut self) -> Result<Expr, String> {
        let mut e = self.multiplicative()?;
        loop {
            let op = match self.peek() {
                Some(Token::Sym("+")) => Op::Add,
                Some(Token::Sym("-")) => Op::Sub,
                Some(Token::Sym("||")) => Op::Concat,
                _ => return Ok(e),
            };
            self.at += 1;
            e = Expr::Binary(op, Box::new(e), Box::new(self.multiplicative()?));
        }
    }

    fn multiplicative(&mut self) -> Result<Expr, String> {
        let mut e = self.unary()?;
        loop {
            let op = match self.peek() {
                Some(Token::Sym("*")) => Op::Mul,
                Some(Token::Sym("/")) => Op::Div,
                Some(Token::Sym("%")) => Op::Rem,
                _ => return Ok(e),
            };
            self.at += 1;
            e = Expr::Binary(op, Box::new(e), Box::new(self.unary()?));
        }
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.eat_sym("-") {
            return Ok(match self.unary()? {
                Expr::Lit(Value::Int(i)) => Expr::Lit(Value::Int(i.wrapping_neg())),
                Expr::Lit(Value::Real(r)) => Expr::Lit(Value::Real(-r)),
                e => Expr::Neg(Box::new(e)),
            });
        }
        if self.eat_sym("+") {
            return self.unary();
        }
        let mut e = self.primary()?;
        while self.eat_sym("::") {
            e = Expr::Cast(Box::new(e), self.type_name()?);
        }
        if self.eat("collate") {
            self.ident()?;
        }
        Ok(e)
    }

    fn param(&mut self, n: usize) -> Expr {
        let index = if n == 0 { self.params } else { n - 1 };
        self.params = self.params.max(index + 1);
        Expr::Param(index)
    }

    fn primary(&mut self) -> Result<Expr, String> {
        let t = self.peek().cloned().ok_or("unexpected end of input")?;
        self.at += 1;
        Ok(match t {
            Token::Int(i) => Expr::Lit(Value::Int(i)),
            Token::Real(r) => Expr::Lit(Value::Real(r)),
            Token::Str(s) => Expr::Lit(Value::Text(s)),
            Token::Blob(b) => Expr::Lit(Value::Blob(b)),
            Token::Param(n) => self.param(n),
            Token::Named(name) => {
                let n = match self.named.iter().position(|x| *x == name) {
                    Some(k) => k + 1,
                    None => {
                        self.named.push(name);
                        self.named.len()
                    }
                };
                self.param(n)
            }
            Token::Sym("(") => {
                if self.is("select") || self.is("values") {
                    let s = self.select()?;
                    self.expect_sym(")")?;
                    Expr::Subquery(Box::new(s))
                } else {
                    let e = self.expr()?;
                    if self.eat_sym(",") {
                        return Err("row values are not supported".into());
                    }
                    self.expect_sym(")")?;
                    e
                }
            }
            Token::Quoted(name) => self.column_tail(name)?,
            Token::Word(w) => {
                let lower = w.to_ascii_lowercase();
                match lower.as_str() {
                    "null" => Expr::Lit(Value::Null),
                    "true" => Expr::Lit(Value::Int(1)),
                    "false" => Expr::Lit(Value::Int(0)),
                    "current_timestamp" | "current_date" | "current_time" | "localtimestamp" if !self.is_sym("(") => {
                        Expr::Func { name: lower, args: Vec::new(), distinct: false, star: false }
                    }
                    "case" => {
                        let operand = if self.is("when") { None } else { Some(Box::new(self.expr()?)) };
                        let mut whens = Vec::new();
                        while self.eat("when") {
                            let w = self.expr()?;
                            self.expect("then")?;
                            whens.push((w, self.expr()?));
                        }
                        let otherwise = if self.eat("else") { Some(Box::new(self.expr()?)) } else { None };
                        self.expect("end")?;
                        Expr::Case { operand, whens, otherwise }
                    }
                    "cast" if self.is_sym("(") => {
                        self.at += 1;
                        let e = self.expr()?;
                        self.expect("as")?;
                        let t = self.type_name()?;
                        self.expect_sym(")")?;
                        Expr::Cast(Box::new(e), t)
                    }
                    "exists" if self.is_sym("(") => {
                        self.at += 1;
                        let s = self.select()?;
                        self.expect_sym(")")?;
                        Expr::Exists(Box::new(s), false)
                    }
                    "not" if self.is("exists") => {
                        self.at += 2;
                        let s = self.select()?;
                        self.expect_sym(")")?;
                        Expr::Exists(Box::new(s), true)
                    }
                    _ if self.is_sym("(") => {
                        self.at += 1;
                        let (mut args, mut distinct, mut star) = (Vec::new(), false, false);
                        if self.eat_sym("*") {
                            star = true;
                        } else if !self.is_sym(")") {
                            distinct = self.eat("distinct");
                            args = self.exprs()?;
                            // string_agg(x, ',' ORDER BY ...) and group_concat(x SEPARATOR ',')
                            if self.eat_all(&["order", "by"]) {
                                self.exprs()?;
                            }
                            if self.eat("separator") {
                                args.push(self.expr()?);
                            }
                        }
                        self.expect_sym(")")?;
                        if self.eat("filter") || self.eat("over") {
                            return Err("window functions and aggregate FILTER are not supported".into());
                        }
                        Expr::Func { name: lower, args, distinct, star }
                    }
                    _ => self.column_tail(w)?,
                }
            }
            t => return Err(format!("unexpected {t:?} in an expression")),
        })
    }

    fn column_tail(&mut self, first: String) -> Result<Expr, String> {
        if self.eat_sym(".") {
            let mut parts = vec![first, self.ident()?];
            while self.eat_sym(".") {
                parts.push(self.ident()?);
            }
            let column = parts.pop().expect("two parts");
            return Ok(Expr::Column(parts.pop(), column));
        }
        Ok(Expr::Column(None, first))
    }
}
