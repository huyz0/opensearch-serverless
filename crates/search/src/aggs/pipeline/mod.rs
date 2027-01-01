//! Pipeline aggregations at OpenSearch 3.10.0: the sibling ones (`avg_bucket`,
//! `sum_bucket`, `min_bucket`, `max_bucket`, `stats_bucket`,
//! `extended_stats_bucket` and `percentiles_bucket`) and the parent
//! ones inside a bucket aggregation (`derivative`, `cumulative_sum` and
//! `bucket_sort`). Parsed beside the aggregations a shard collects, checked as
//! `AggregatorFactories.Builder.validate` checks them, and computed after the
//! final reduce over the rendered buckets of the aggregation their
//! `buckets_path` names.

pub mod compute;
mod moving;
mod moving_parse;
pub mod parent;
pub mod parent_parse;
pub mod parse;
pub mod script;
mod script_parse;
mod serial_parse;
mod sort_parse;

#[cfg(test)]
mod bucket_stats_tests;
#[cfg(test)]
mod derivative_unit_tests;
#[cfg(test)]
mod moving_tests;
#[cfg(test)]
mod nested_tests;
#[cfg(test)]
mod parent_parse_tests;
#[cfg(test)]
mod parent_path_tests;
#[cfg(test)]
mod parent_tests;
#[cfg(test)]
mod script_expression_tests;
#[cfg(test)]
mod script_tests;
#[cfg(test)]
mod serial_tests;

#[cfg(test)]
mod pipeline_tests;

/// What a sibling pipeline aggregation computes over its buckets' values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipelineKind {
    /// `avg_bucket`.
    Avg,
    /// `sum_bucket`.
    Sum,
    /// `min_bucket`.
    Min,
    /// `max_bucket`.
    Max,
    /// `stats_bucket`.
    Stats,
    /// `extended_stats_bucket`.
    ExtendedStats,
    /// `percentiles_bucket`.
    Percentiles,
    /// `derivative`, a parent pipeline.
    Derivative,
    /// `cumulative_sum`, a parent pipeline.
    CumulativeSum,
    /// `bucket_sort`, a parent pipeline.
    BucketSort,
    /// `serial_diff`, a parent pipeline.
    SerialDiff,
    /// `bucket_script`, a parent pipeline that runs Painless.
    BucketScript,
    /// `bucket_selector`, a parent pipeline that runs Painless.
    BucketSelector,
    /// `moving_fn`, a parent pipeline that runs Painless over a window.
    MovingFn,
}

impl PipelineKind {
    /// The kind a type name in `aggs` names.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "avg_bucket" => Self::Avg,
            "sum_bucket" => Self::Sum,
            "min_bucket" => Self::Min,
            "max_bucket" => Self::Max,
            "stats_bucket" => Self::Stats,
            "extended_stats_bucket" => Self::ExtendedStats,
            "percentiles_bucket" => Self::Percentiles,
            "derivative" => Self::Derivative,
            "cumulative_sum" => Self::CumulativeSum,
            "bucket_sort" => Self::BucketSort,
            "serial_diff" => Self::SerialDiff,
            "bucket_script" => Self::BucketScript,
            "bucket_selector" => Self::BucketSelector,
            "moving_fn" => Self::MovingFn,
            _ => return None,
        })
    }

    /// [`Self::from_name`], less the pipelines that run a script while the
    /// node does not compile Painless.
    pub fn served(name: &str) -> Option<Self> {
        Self::from_name(name)
            .filter(|k| !k.runs_script() || crate::painless_switch::native_compile())
    }

    /// The name in a request.
    pub fn name(self) -> &'static str {
        match self {
            Self::Avg => "avg_bucket",
            Self::Sum => "sum_bucket",
            Self::Min => "min_bucket",
            Self::Max => "max_bucket",
            Self::Stats => "stats_bucket",
            Self::ExtendedStats => "extended_stats_bucket",
            Self::Percentiles => "percentiles_bucket",
            Self::Derivative => "derivative",
            Self::CumulativeSum => "cumulative_sum",
            Self::BucketSort => "bucket_sort",
            Self::SerialDiff => "serial_diff",
            Self::BucketScript => "bucket_script",
            Self::BucketSelector => "bucket_selector",
            Self::MovingFn => "moving_fn",
        }
    }

    /// Whether the pipeline sits inside the bucket aggregation it works on
    /// and changes its buckets, rather than beside it.
    pub fn is_parent(self) -> bool {
        matches!(
            self,
            Self::Derivative
                | Self::CumulativeSum
                | Self::BucketSort
                | Self::SerialDiff
                | Self::BucketScript
                | Self::BucketSelector
                | Self::MovingFn
        )
    }

    /// The type `typed_keys` writes before the result's name
    /// (`InternalAggregation.getWriteableName`).
    pub fn result_type(self) -> &'static str {
        match self {
            Self::Avg | Self::Sum => "simple_value",
            Self::Min | Self::Max => "bucket_metric_value",
            Self::Stats => "stats_bucket",
            Self::ExtendedStats => "extended_stats_bucket",
            Self::Percentiles => "percentiles_bucket",
            // `InternalDerivative` names its own type; the others are
            // `InternalSimpleValue`.
            Self::Derivative => "derivative",
            Self::CumulativeSum | Self::SerialDiff => "simple_value",
            Self::BucketSort => "bucket_sort",
            Self::BucketScript | Self::MovingFn => "simple_value",
            Self::BucketSelector => "bucket_selector",
        }
    }

    /// Whether the pipeline runs a script, which only a node that compiles
    /// Painless serves.
    pub fn runs_script(self) -> bool {
        matches!(
            self,
            Self::BucketScript | Self::BucketSelector | Self::MovingFn
        )
    }
}

/// What a bucket contributes: its document count, or a metric of one of its
/// sub-aggregations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BucketValue {
    /// `_count`.
    Count,
    /// `_key`, which only a `bucket_sort` reads.
    Key,
    /// `sub` or `sub.metric`: the value of the named member of the
    /// sub-aggregation's body (`value` when no metric is named).
    Sub {
        /// The sub-aggregation's name.
        name: String,
        /// The member of its body.
        metric: String,
    },
    /// A path this node reads no value from: the aggregation alone, or more
    /// than two elements. It validates as Java does, then is refused.
    Other {
        /// The element after the aggregation's, if any.
        second: Option<String>,
    },
}

/// One pipeline aggregation of a request.
#[derive(Clone, Debug, PartialEq)]
pub struct PipelineAgg {
    /// The aggregation's name, its key in the response.
    pub name: String,
    /// What it computes.
    pub kind: PipelineKind,
    /// The path as written, for messages.
    pub path: String,
    /// The aggregation whose buckets it reads: the one beside a sibling
    /// pipeline, the one holding a parent pipeline.
    pub agg: String,
    /// What it reads from each bucket.
    pub value: BucketValue,
    /// `gap_policy` of `insert_zeros`: a bucket with no value counts as 0
    /// rather than being skipped.
    pub insert_zeros: bool,
    /// The bucket aggregation a parent pipeline sits in; `None` for a
    /// sibling.
    pub host: Option<String>,
    /// A `serial_diff`'s `lag`; 1 for every other pipeline.
    pub lag: usize,
    /// A `bucket_sort`'s sorts and window; `None` for every other pipeline.
    pub sort: Option<SortSpec>,
    /// A `bucket_script`'s or `bucket_selector`'s script and variables;
    /// `None` for every other pipeline.
    pub script: Option<Box<script::ScriptPipe>>,
    /// A `percentiles_bucket`'s or `extended_stats_bucket`'s options, when
    /// the body set any; `None` keeps the builder's defaults.
    pub options: Option<Box<SiblingOptions>>,
}

/// The options of the sibling pipelines that take more than a path and a gap
/// policy.
#[derive(Clone, Debug, PartialEq)]
pub enum SiblingOptions {
    /// A `percentiles_bucket`'s `percents` and `keyed`.
    Percentiles {
        /// The percents asked for, each from 0 to 100.
        percents: Vec<f64>,
        /// Whether `values` is an object keyed by percent, not a list.
        keyed: bool,
    },
    /// An `extended_stats_bucket`'s `sigma`, at least 0.
    Sigma(f64),
    /// A `derivative`'s `unit`, in milliseconds: each result is also
    /// written per unit of the bucket keys' distance, as
    /// `normalized_value`.
    Unit(f64),
}

/// `PercentilesBucketPipelineAggregationBuilder`'s default `percents`.
pub const DEFAULT_PERCENTS: [f64; 7] = [1.0, 5.0, 25.0, 50.0, 75.0, 95.0, 99.0];

/// `ExtendedStatsBucketPipelineAggregationBuilder`'s default `sigma`.
pub const DEFAULT_SIGMA: f64 = 2.0;

/// A `bucket_sort`'s sorts and window over its buckets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SortSpec {
    /// What each sort reads from a bucket, and whether it is descending.
    pub fields: Vec<(BucketValue, bool)>,
    /// The buckets skipped from the front.
    pub from: usize,
    /// The most buckets kept; all when `None`.
    pub size: Option<usize>,
}
