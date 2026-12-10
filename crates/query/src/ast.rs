//! The syntax tree of the statements this slice accepts.

/// A literal value.
#[derive(Debug, Clone, PartialEq)]
pub enum Lit {
    /// A string.
    Str(String),
    /// An integer.
    Int(i64),
    /// A decimal.
    Float(f64),
    /// A boolean.
    Bool(bool),
    /// The null literal.
    Null,
}

/// A comparison operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    /// `=`
    Eq,
    /// `<>` or `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

/// A text-search function call.
#[derive(Debug, Clone, PartialEq)]
pub struct Relevance {
    /// The function name, lower case.
    pub func: String,
    /// The fields searched and their boosts.
    pub fields: Vec<(String, f64)>,
    /// The query text.
    pub query: String,
    /// The named options, in the order written.
    pub options: Vec<(String, Lit)>,
}

/// A condition of a `WHERE`.
#[derive(Debug, Clone, PartialEq)]
pub enum Pred {
    /// All of these.
    And(Vec<Pred>),
    /// Any of these.
    Or(Vec<Pred>),
    /// Not this.
    Not(Box<Pred>),
    /// A field against a literal.
    Cmp(String, CmpOp, Lit),
    /// A field between two literals, negated by the flag.
    Between(String, Lit, Lit, bool),
    /// A field among literals, negated by the flag.
    In(String, Vec<Lit>, bool),
    /// A field is (not, by the flag) null.
    IsNull(String, bool),
    /// A field like a pattern, negated by the flag.
    Like(String, String, bool),
    /// A text-search function.
    Rel(Relevance),
    /// A comparison with a function or arithmetic on either side, pushed as a script query.
    Script(crate::expr::Expr, CmpOp, crate::expr::Expr),
}

/// One item of a select list.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// `*`
    Star,
    /// Every field but these (PPL `fields - a, b`).
    StarExcept(Vec<String>),
    /// A field, with its alias.
    Field(String, Option<String>),
    /// An aggregate (`count`, `sum`, `avg`, `min`, `max`) over a field or `*`, with its alias.
    Agg(Agg, Option<String>),
    /// A scalar expression, its alias and its text as written (the column's name).
    Expr(crate::expr::Expr, Option<String>, String),
    /// The leaf columns of the flattened object `Select::flatten[i]` (PPL `flatten`).
    Flatten(usize),
    /// The values of the window `Select::windows[i]` (PPL `trendline`, `streamstats`, `eventstats`).
    Window(usize),
}

/// An aggregate call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agg {
    /// The function, lower case.
    pub func: String,
    /// The field, or `None` for `*`.
    pub field: Option<String>,
    /// `count(DISTINCT field)`.
    pub distinct: bool,
    /// The second argument as written (the percent of `percentile(age, 90)`).
    pub arg: Option<String>,
}

impl Agg {
    /// The name the plugin gives the column: `count(*)`, `sum(age)`, `count(distinct city)`.
    #[must_use]
    pub fn name(&self) -> String {
        // ALLOC: one name, bounded by the identifier limit.
        format!(
            "{}({}{}{})",
            self.func,
            if self.distinct && self.func == "count" {
                "distinct "
            } else {
                ""
            },
            self.field.as_deref().unwrap_or("*"),
            self.arg
                .as_ref()
                .map_or(String::new(), |a| format!(", {a}"))
        )
    }
}

/// A `HAVING` comparison of an aggregate (by call or alias) with a literal.
#[derive(Debug, Clone, PartialEq)]
pub struct Having {
    /// The aggregate's call or alias as written.
    pub target: String,
    /// The comparison.
    pub op: CmpOp,
    /// The literal.
    pub lit: Lit,
}

/// One `ORDER BY` key.
#[derive(Debug, Clone, PartialEq)]
pub struct Order {
    /// The field.
    pub field: String,
    /// Whether descending.
    pub desc: bool,
    /// `NULLS FIRST` (true) or `NULLS LAST` (false) when written.
    pub nulls_first: Option<bool>,
}

/// The language a statement was written in: it decides type names and error texts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// SQL.
    Sql,
    /// PPL.
    Ppl,
}

/// A `SELECT`.
#[derive(Debug, Clone, PartialEq)]
pub struct Select {
    pub(crate) dialect: Dialect,
    pub(crate) items: Vec<Item>,
    pub(crate) from: Vec<String>,
    pub(crate) filter: Option<Pred>,
    pub(crate) distinct: bool,
    pub(crate) group: Vec<String>,
    pub(crate) having: Vec<Having>,
    /// A PPL `where` after `stats` with an `or`, as groups that must all hold: a group row stays
    /// when, in every group, any comparison holds.
    pub(crate) having_or: Vec<Vec<Having>>,
    pub(crate) order: Vec<Order>,
    pub(crate) limit: Option<u64>,
    pub(crate) offset: u64,
    /// The fields a PPL `dedup` keeps the first row of; empty when there is none.
    pub(crate) dedup: Vec<String>,
    /// The constants a PPL `fillnull` puts in place of a missing value, by field.
    pub(crate) fills: Vec<(String, Lit)>,
    /// The objects a PPL `flatten` lifts the leaves of, each with the names it was given.
    pub(crate) flatten: Vec<(String, Vec<String>)>,
    /// The window commands, in the order written; a result with any is computed in memory.
    pub(crate) windows: Vec<Window>,
    /// The `head` that follows a window command: the rows kept, as `(offset, count)`.
    pub(crate) after: Option<(u64, u64)>,
    /// A PPL `reverse` after a sort and a `head`: the rows the head kept, turned around.
    pub(crate) reverse_page: bool,
    /// A PPL `join` or `lookup` of a second index, computed in memory over one page a side.
    pub(crate) join: Option<Box<Join>>,
}

/// Which side of a join a column comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Left,
    Right,
}

/// A PPL `join` or `lookup`: the other index, the keys, and the columns kept.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Join {
    /// The other index.
    pub(crate) index: String,
    /// `lookup`: the first matching row only, and a name on both sides takes the other side's value.
    pub(crate) lookup: bool,
    /// Keep the left rows that match nothing.
    pub(crate) outer: bool,
    /// The aliases of the two sides, as written (`left=l right=r`).
    pub(crate) aliases: (String, String),
    /// The key pairs, `(left field, right field)`.
    pub(crate) on: Vec<(String, String)>,
    /// The `fields` list: a name, with its side when it was written with an alias.
    pub(crate) out: Option<Vec<(Option<Side>, String)>>,
    /// The `head` that follows: the rows kept, as `(offset, count)`.
    pub(crate) after: Option<(u64, u64)>,
    /// The column names as a SQL statement wrote them (`a.name`), one a kept column.
    pub(crate) labels: Option<Vec<String>>,
    /// A SQL `WHERE` condition on the right side only, pushed into its search.
    pub(crate) right_filter: Option<Pred>,
    /// A SQL `ORDER BY` of one kept column: its position and whether descending.
    pub(crate) sort: Option<(usize, bool)>,
    /// The last of `out` is a column the `ORDER BY` reads that the select list does not name:
    /// kept for the sort, dropped from the answer.
    pub(crate) hidden: bool,
}

/// What a window looks over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Frame {
    /// `trendline sma(n, f)`: the mean of the last `n` rows, once there are `n`.
    Trend(usize),
    /// `streamstats`: the rows so far, or the last `window` of them.
    Stream(Option<usize>),
    /// `eventstats`: every row of the group.
    Event,
    /// SQL `sum(f) over (... order by k)` and the other aggregates: the partition's rows up to
    /// and including every row that ties with this one on the order key.
    Running,
    /// SQL `rank()`, `dense_rank()` and `row_number()`: the place in the partition's order.
    Rank(Ranking),
}

/// A SQL ranking function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ranking {
    /// Ties share a rank and leave a gap.
    Rank,
    /// Ties share a rank and leave no gap.
    Dense,
    /// Every row its own number.
    RowNumber,
}

/// One window column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) frame: Frame,
    /// `count`, `sum`, `avg`, `min`, `max`; `sma` for a trendline.
    pub(crate) func: String,
    /// The field read, or `None` for `count()`.
    pub(crate) field: Option<String>,
    /// The field `eventstats` groups by.
    pub(crate) by: Option<String>,
    pub(crate) alias: String,
    /// SQL `OVER (ORDER BY field [DESC])`: the field and whether descending.
    pub(crate) order: Option<(String, bool)>,
    /// Written in SQL (`func(..) OVER (..)`), not as a PPL command.
    pub(crate) sql: bool,
}

impl Select {
    /// Whether the statement is SQL (not PPL).
    #[must_use]
    pub fn is_sql(&self) -> bool {
        self.dialect == Dialect::Sql
    }

    /// The names after `FROM`, as written (unquoted), before any resolution.
    #[must_use]
    pub fn index_names(&self) -> &[String] {
        &self.from
    }

    /// The other index of a PPL `join` or `lookup`, when the statement has one.
    #[must_use]
    pub fn join_index(&self) -> Option<&str> {
        self.join.as_deref().map(|j| j.index.as_str())
    }
}

/// A statement.
#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    /// A `SELECT`.
    Select(Box<Select>),
    /// `SHOW TABLES LIKE pattern`.
    ShowTables {
        /// The pattern.
        pattern: String,
    },
    /// `DESCRIBE TABLES LIKE pattern [COLUMNS LIKE pattern]`.
    DescribeTables {
        /// The table pattern.
        pattern: String,
        /// The column pattern.
        columns: Option<String>,
    },
}
