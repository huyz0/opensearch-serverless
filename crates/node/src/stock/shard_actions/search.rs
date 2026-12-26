//! The search phases a Java coordinator runs on a Rust-held shard:
//! query-then-fetch, as `SearchService` serves them.
//!
//! The query phase runs the shard's top `from + size` hits by score and
//! keeps what it found in [`Contexts`] under a context id; the hits are
//! named by their position in that top, which is what the coordinator sends
//! back to fetch. A fetch reads the rows asked for and frees the context, as
//! a single-session reader context is freed after its fetch. A search that
//! reaches one shard is answered query and fetch at once, keeping nothing.
//!
//! What the engines do not serve yet is refused by name: sorting by a
//! field, highlighting, stored and docvalue fields, an index boost, and
//! scroll, point-in-time and DFS searches. Aggregations are those the
//! source reader reads, answered by [`aggs`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_stock_wire::search::actions::{CAN_MATCH, FETCH_ID, FREE_CONTEXT, QUERY};
use oss_stock_wire::search::{
    CanMatchResponse, ContextId, FetchSearchResult, FreeContextRequest, FreeContextResponse,
    QueryFetchSearchResult, QueryResult, QuerySearchResult, ScoreDoc, SearchHit, SearchHits,
    ShardFetchSearchRequest, ShardSearchRequest, TopDocs, TopHits, TotalHits,
};
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::{DocumentField, GenericValue};
use oss_transport::actions::search_shard::hit_options::{Sort, SortOrder};
use oss_transport::actions::search_shard::{HitOptions, Node, Query, Source};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Handlers, Request};
use oss_transport::stream::{Input, Output};

use super::contexts::{Contexts, Limits};
use super::{SearchAsk, Searched, Shards, Top, refuse};
use super::{aggs, aggs_tree};

/// `search.default_keep_alive`'s default: how long a query phase's result
/// waits for its fetch.
const KEEP_ALIVE: Duration = Duration::from_secs(5 * 60);

/// `size` when the source sets none.
const DEFAULT_SIZE: i32 = 10;

/// `index.max_result_window`'s default: the most `from + size` may reach.
const MAX_RESULT_WINDOW: i32 = 10_000;

/// `track_total_hits: true`, as the source carries it.
const TRACK_ALL: i32 = i32::MAX;

/// Adds the search phases' handlers, answering from `shards`.
pub(super) fn add(handlers: &mut Handlers, shards: Arc<dyn Shards>) {
    let contexts = Arc::new(Contexts::new(&session(), Limits::DEFAULT));
    handlers.insert(
        QUERY.to_owned(),
        Arc::new(QueryPhase {
            shards: Arc::clone(&shards),
            contexts: Arc::clone(&contexts),
        }),
    );
    handlers.insert(
        FETCH_ID.to_owned(),
        Arc::new(FetchPhase {
            contexts: Arc::clone(&contexts),
        }),
    );
    handlers.insert(CAN_MATCH.to_owned(), Arc::new(CanMatch { shards }));
    handlers.insert(FREE_CONTEXT.to_owned(), Arc::new(FreeContext { contexts }));
}

/// A session id for this node's contexts, random as `SearchService`'s, so
/// an id from before a restart names nothing after it.
fn session() -> String {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 11];
    if ring::rand::SystemRandom::new().fill(&mut bytes).is_err() {
        // Without randomness the start time still tells restarts apart.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        bytes.copy_from_slice(&nanos.to_be_bytes()[5..]);
    }
    // ALLOC: one session name a node.
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn held(shards: &dyn Shards, shard: &ShardId) -> Result<(), RemoteException> {
    shards
        .copy(shard)
        .map(|_| ())
        .ok_or_else(|| refuse::not_held(shard))
}

/// What the engines are asked, and the window the coordinator asked for.
#[derive(Debug)]
struct Plan {
    source: Source,
    from: i32,
    size: i32,
}

/// A source with every field at its default: match-all, the first ten hits.
fn default_source() -> Source {
    Source {
        query: None,
        from: -1,
        size: -1,
        min_score: None,
        terminate_after: 0,
        timeout_millis: None,
        track_total_hits_up_to: None,
        fetch_source: None,
        aggregations: Vec::new(),
        pipelines: Vec::new(),
    }
}

fn not_served(what: &str) -> RemoteException {
    // ALLOC: one message per refused request.
    // ALLOC: one message per refused request.
    refuse::unsupported(format!(
        "{what} on a shard a rust node holds is not served yet"
    ))
}

/// Refuses the hit-shaping parts the engines do not serve: anything but the
/// default order by score.
fn check_options(options: &HitOptions) -> Result<(), RemoteException> {
    // Only a lone `_score` descending is no sort to `SortBuilder.buildSort`.
    if let Some(sort) = &options.sort
        && !matches!(sort.as_slice(), [] | [Sort::Score(SortOrder::Desc)])
    {
        return Err(not_served("sorting by a field or ascending score"));
    }
    if options.highlight.is_some() {
        return Err(not_served("highlighting"));
    }
    if options.docvalue_fields.is_some() {
        return Err(not_served("docvalue_fields"));
    }
    if options.stored_fields.is_some() {
        return Err(not_served("stored_fields"));
    }
    Ok(())
}

/// `query` filtered by the aliases' `filter`, as
/// `DefaultSearchContext.buildFilteredQuery` joins them.
fn filtered(query: Option<Node>, filter: Node) -> Node {
    let query = query.unwrap_or(Node {
        query: Query::MatchAll,
        boost: 1.0,
        name: None,
    });
    Node {
        query: Query::Bool {
            // ALLOC: two one-query lists a filtered search.
            must: vec![query],
            must_not: Vec::new(),
            should: Vec::new(),
            filter: vec![filter],
            adjust_pure_negative: true,
            minimum_should_match: None,
        },
        boost: 1.0,
        name: None,
    }
}

fn plan(asked: &ShardSearchRequest) -> Result<Plan, RemoteException> {
    if let Some(phase) = asked.unported_phase() {
        // ALLOC: one message per refused request.
        return Err(not_served(&format!("a {phase} search")));
    }
    if asked.index_boost.to_bits() != 1.0f32.to_bits() {
        return Err(not_served("an index boost"));
    }
    let mut source = match &asked.source {
        Some(s) => {
            check_options(s.options())?;
            // ALLOC: one source a query phase, bounded as the stock reader
            // bounded the bytes it came from.
            s.source().clone()
        }
        None => default_source(),
    };
    let from = source.from.max(0);
    let size = if source.size < 0 {
        DEFAULT_SIZE
    } else {
        source.size
    };
    let window = from.saturating_add(size);
    if window > MAX_RESULT_WINDOW {
        // ALLOC: one message per refused request.
        return Err(refuse::unsupported(format!(
            "Result window is too large, from + size must be less than or equal to: \
             [{MAX_RESULT_WINDOW}] but was [{window}]"
        )));
    }
    aggs_tree::check(&source.aggregations)?;
    source.from = 0;
    // `size: 0` collects no hits whatever `from` says.
    source.size = if size == 0 { 0 } else { window };
    if let Some(filter) = &asked.alias_filter.filter {
        // ALLOC: the alias filter's query, once a filtered query phase.
        source.query = Some(filtered(source.query.take(), filter.query().clone()));
    }
    Ok(Plan { source, from, size })
}

fn total(top: &Top) -> TotalHits {
    TotalHits {
        value: i64::try_from(top.total).unwrap_or(i64::MAX),
        lower_bound: !top.exact,
    }
}

fn top_docs(top: &Top) -> Result<TopDocs, RemoteException> {
    // ALLOC: one doc a hit, at most the window the source reader bounds.
    let mut docs = Vec::with_capacity(top.scores.len());
    for (at, score) in top.scores.iter().enumerate() {
        let doc = i32::try_from(at)
            .map_err(|_| refuse::illegal_state("a top past an int of hits".to_owned()))?;
        docs.push(ScoreDoc { doc, score: *score });
    }
    Ok(TopDocs {
        total: total(top),
        max_score: top.max_score.unwrap_or(f32::NAN),
        hits: TopHits::Scores(docs),
    })
}

/// The hits at `positions`, as a fetch phase answers them.
fn hits(searched: &dyn Searched, positions: &[usize]) -> Result<SearchHits, RemoteException> {
    let top = searched.top();
    let rows = searched.rows(positions)?;
    if rows.len() != positions.len() {
        // ALLOC: one message per failed fetch.
        return Err(refuse::illegal_state(format!(
            "the reader answered {} rows for {} hits",
            rows.len(),
            positions.len()
        )));
    }
    // ALLOC: one hit a row asked for, bounded by the top it was asked from.
    let mut hits = Vec::with_capacity(rows.len());
    for (row, at) in rows.into_iter().zip(positions) {
        let mut hit = SearchHit::new(Some(row.id));
        hit.score = top.scores.get(*at).copied().unwrap_or(f32::NAN);
        hit.source = row.source;
        hit.matched_queries = row.matched;
        if let Some(routing) = row.routing {
            // ALLOC: one field a routed hit.
            let name = "_routing".to_owned();
            hit.meta_fields = vec![(
                name.clone(),
                DocumentField {
                    name,
                    values: vec![GenericValue::String(routing)],
                },
            )];
        }
        hits.push(hit);
    }
    Ok(SearchHits {
        total: Some(total(top)),
        max_score: top.max_score.unwrap_or(f32::NAN),
        hits,
        sort_fields: None,
        collapse_field: None,
        collapse_values: None,
    })
}

fn written(result: Result<(), oss_stock_wire::Error>) -> Result<(), RemoteException> {
    // ALLOC: one message per answer not written.
    result.map_err(|e| refuse::illegal_state(format!("the answer was not written: {e}")))
}

/// Refuses a top the coordinator would merge wrong: more hits than the
/// window, scores out of order or not numbers, a best score that is not
/// the first, a total short of its hits, or a lower bound where an exact
/// total was asked; and a timed-out search where partial results are not
/// accepted, as `QueryPhase` throws "Time exceeded".
fn check_top(top: &Top, plan: &Plan, partial: bool) -> Result<(), RemoteException> {
    let window = usize::try_from(plan.source.size).unwrap_or(0);
    let bad = |what: String| Err(refuse::illegal_state(what));
    if top.scores.len() > window {
        // ALLOC: one message per failed query phase.
        return bad(format!(
            "the reader answered {} hits for a window of {window}",
            top.scores.len()
        ));
    }
    let ordered = top.scores.iter().all(|s| !s.is_nan())
        && top.scores.windows(2).all(|w| matches!(w, [a, b] if a >= b));
    let best = match (top.scores.first(), top.max_score) {
        (Some(first), Some(max)) => first.to_bits() == max.to_bits(),
        (None, _) => true,
        (Some(_), None) => false,
    };
    if !ordered || !best {
        // ALLOC: one message per failed query phase.
        return bad("the reader answered hits out of score order".to_owned());
    }
    if top.total < top.scores.len() as u64 {
        // ALLOC: one message per failed query phase.
        return bad("the reader answered a total short of its hits".to_owned());
    }
    if plan.source.track_total_hits_up_to == Some(TRACK_ALL) && !top.exact {
        // ALLOC: one message per failed query phase.
        return bad("the reader answered a lower bound for an exact total".to_owned());
    }
    if top.timed_out && !partial {
        // ALLOC: one message per failed query phase.
        return bad("Time exceeded".to_owned());
    }
    Ok(())
}

/// `indices:data/read/search[phase/query]`.
struct QueryPhase {
    shards: Arc<dyn Shards>,
    contexts: Arc<Contexts>,
}

impl Handler for QueryPhase {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let asked = ShardSearchRequest::read(&mut Input::new(request.message))
            .map_err(|e| refuse::malformed(&e))?;
        held(self.shards.as_ref(), &asked.shard)?;
        let plan = plan(&asked)?;
        let searched = self.shards.search(&SearchAsk {
            shard: &asked.shard,
            source: &plan.source,
            now_millis: asked.now_millis,
        })?;
        let top = searched.top();
        check_top(top, &plan, asked.allow_partial_search_results)?;
        // Written before a context is kept, so a refusal keeps none.
        let aggregations = aggs::write(&plan.source.aggregations, &top.aggregations)?;
        let single = asked.number_of_shards == 1;
        // Nothing to fetch, or fetched now: no context is kept, as
        // `SearchService` frees a single-session context with no hits.
        let context = if single || top.scores.is_empty() {
            self.contexts.unkept()
        } else {
            self.contexts
                .put(Arc::clone(&searched), KEEP_ALIVE, Instant::now())?
        };
        // ALLOC: the context id twice an answer, a session name each.
        let mut result = QueryResult::new(context.clone(), top_docs(top)?);
        result.from = plan.from;
        result.size = plan.size;
        result.timed_out = top.timed_out;
        result.terminated_early = top.terminated_early;
        result.aggregations = aggregations;
        // A Java coordinator reads the request back from the result, as
        // `SearchService` sets it, to stamp its network times on it.
        result.request = Some(asked);
        let query = QuerySearchResult::Result(Box::new(result));
        if !single {
            let answered = written(query.write(out));
            if answered.is_err() {
                // Nobody will fetch what the coordinator never heard of.
                self.contexts.free(&context);
            }
            return answered;
        }
        let from = usize::try_from(plan.from).unwrap_or(0);
        // ALLOC: one position a hit past `from`, at most the window.
        let positions: Vec<usize> = (from..top.scores.len()).collect();
        let fetch = FetchSearchResult {
            context,
            hits: hits(searched.as_ref(), &positions)?,
        };
        written(QueryFetchSearchResult { query, fetch }.write(out))
    }
}

/// `SearchContextMissingException`'s words; the exception itself carries
/// fields the transport's writer does not write, so it goes as an
/// `IllegalStateException`, which the coordinator reports the same way: a
/// failed shard.
fn missing(id: &ContextId) -> RemoteException {
    // ALLOC: one message per refused fetch.
    refuse::illegal_state(format!("No search context found for id [{}]", id.id))
}

/// `indices:data/read/search[phase/fetch/id]`.
struct FetchPhase {
    contexts: Arc<Contexts>,
}

impl Handler for FetchPhase {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let asked = ShardFetchSearchRequest::read(&mut Input::new(request.message))
            .map_err(|e| refuse::malformed(&e))?;
        let id = &asked.fetch.context;
        let searched = self
            .contexts
            .get(id, Instant::now())
            .ok_or_else(|| missing(id))?;
        // The context is single-session: freed after its fetch, whether the
        // fetch succeeds or not.
        self.contexts.free(id);
        let count = searched.top().scores.len();
        // ALLOC: one position a doc id the transport's frame bound carried.
        let mut positions = Vec::with_capacity(asked.fetch.doc_ids.len());
        for doc in &asked.fetch.doc_ids {
            match usize::try_from(*doc) {
                Ok(at) if at < count => positions.push(at),
                _ => {
                    // ALLOC: one message per refused fetch.
                    return Err(refuse::illegal_state(format!(
                        "doc id [{doc}] is not a hit of search context [{}]",
                        id.id
                    )));
                }
            }
        }
        let fetched = FetchSearchResult {
            // ALLOC: the context id, once a fetch.
            context: id.clone(),
            hits: hits(searched.as_ref(), &positions)?,
        };
        written(fetched.write(out))
    }
}

/// `indices:data/read/search[can_match]`: every held shard may match, so
/// the coordinator searches it.
struct CanMatch {
    shards: Arc<dyn Shards>,
}

impl Handler for CanMatch {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let asked = ShardSearchRequest::read(&mut Input::new(request.message))
            .map_err(|e| refuse::malformed(&e))?;
        held(self.shards.as_ref(), &asked.shard)?;
        written(
            CanMatchResponse {
                can_match: true,
                min_max: None,
            }
            .write(out),
        )
    }
}

/// `indices:data/read/search[free_context]`.
struct FreeContext {
    contexts: Arc<Contexts>,
}

impl Handler for FreeContext {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let asked = FreeContextRequest::read(&mut Input::new(request.message))
            .map_err(|e| refuse::malformed(&e))?;
        let freed = self.contexts.free(&asked.context);
        written(FreeContextResponse { freed }.write(out))
    }
}
