//! Stock script interface descriptions for the installed execution contexts.

pub(super) const EXPRESSION: u8 = 1;
pub(super) const MUSTACHE: u8 = 2;
pub(super) const PAINLESS: u8 = 4;
pub(super) const KNN: u8 = 8;

pub(super) struct Context {
    pub(super) name: &'static str,
    pub(super) languages: u8,
    pub(super) methods: &'static [ScriptMethod],
}

pub(super) struct ScriptMethod {
    pub(super) name: &'static str,
    pub(super) result: &'static str,
    pub(super) params: &'static [(&'static str, &'static str)],
}

const fn method(name: &'static str, result: &'static str) -> ScriptMethod {
    ScriptMethod {
        name,
        result,
        params: &[],
    }
}

pub(super) const CONTEXTS: &[Context] = &[
    Context {
        name: "aggregation_selector",
        languages: PAINLESS | EXPRESSION,
        methods: &[
            method("execute", "boolean"),
            method("getParams", "java.util.Map"),
        ],
    },
    Context {
        name: "aggs",
        languages: PAINLESS,
        methods: &[
            method("execute", "java.lang.Object"),
            method("getDoc", "java.util.Map"),
            method("getParams", "java.util.Map"),
            method("get_score", "java.lang.Number"),
            method("get_value", "java.lang.Object"),
        ],
    },
    Context {
        name: "aggs_combine",
        languages: PAINLESS,
        methods: &[
            method("execute", "java.lang.Object"),
            method("getParams", "java.util.Map"),
            method("getState", "java.util.Map"),
        ],
    },
    Context {
        name: "aggs_init",
        languages: PAINLESS,
        methods: &[
            method("execute", "void"),
            method("getParams", "java.util.Map"),
            method("getState", "java.lang.Object"),
        ],
    },
    Context {
        name: "aggs_map",
        languages: PAINLESS,
        methods: &[
            method("execute", "void"),
            method("getDoc", "java.util.Map"),
            method("getParams", "java.util.Map"),
            method("getState", "java.util.Map"),
            method("get_score", "double"),
        ],
    },
    Context {
        name: "aggs_reduce",
        languages: PAINLESS,
        methods: &[
            method("execute", "java.lang.Object"),
            method("getParams", "java.util.Map"),
            method("getStates", "java.util.List"),
        ],
    },
    Context {
        name: "bucket_aggregation",
        languages: PAINLESS | EXPRESSION,
        methods: &[
            method("execute", "java.lang.Number"),
            method("getParams", "java.util.Map"),
        ],
    },
    Context {
        name: "field",
        languages: PAINLESS | EXPRESSION,
        methods: &[
            method("execute", "java.lang.Object"),
            method("getDoc", "java.util.Map"),
            method("getParams", "java.util.Map"),
        ],
    },
    Context {
        name: "filter",
        languages: PAINLESS,
        methods: &[
            method("execute", "boolean"),
            method("getDoc", "java.util.Map"),
            method("getParams", "java.util.Map"),
        ],
    },
    Context {
        name: "ingest",
        languages: PAINLESS,
        methods: &[
            ScriptMethod {
                name: "execute",
                result: "void",
                params: &[("java.util.Map", "ctx")],
            },
            method("getParams", "java.util.Map"),
        ],
    },
    Context {
        name: "moving-function",
        languages: PAINLESS,
        methods: &[ScriptMethod {
            name: "execute",
            result: "double",
            params: &[("java.util.Map", "params"), ("double[]", "values")],
        }],
    },
    Context {
        name: "number_sort",
        languages: PAINLESS | EXPRESSION,
        methods: &[
            method("execute", "double"),
            method("getDoc", "java.util.Map"),
            method("getParams", "java.util.Map"),
            method("get_score", "double"),
        ],
    },
    Context {
        name: "score",
        languages: PAINLESS | EXPRESSION | KNN,
        methods: &[
            ScriptMethod {
                name: "execute",
                result: "double",
                params: &[(
                    "org.opensearch.script.ScoreScript$ExplanationHolder",
                    "explanation",
                )],
            },
            method("getDoc", "java.util.Map"),
            method("getParams", "java.util.Map"),
            method("get_score", "double"),
        ],
    },
    Context {
        name: "template",
        languages: MUSTACHE,
        methods: &[
            method("execute", "java.lang.String"),
            method("getParams", "java.util.Map"),
        ],
    },
    Context {
        name: "terms_set",
        languages: PAINLESS,
        methods: &[
            method("execute", "java.lang.Number"),
            method("getDoc", "java.util.Map"),
            method("getParams", "java.util.Map"),
        ],
    },
    Context {
        name: "trigger",
        languages: PAINLESS,
        methods: &[
            ScriptMethod {
                name: "execute",
                result: "boolean",
                params: &[(
                    "org.opensearch.alerting.script.QueryLevelTriggerExecutionContext",
                    "ctx",
                )],
            },
            method("getParams", "java.util.Map"),
        ],
    },
    Context {
        name: "update",
        languages: PAINLESS,
        methods: &[
            method("execute", "void"),
            method("getCtx", "java.util.Map"),
            method("getParams", "java.util.Map"),
        ],
    },
];
