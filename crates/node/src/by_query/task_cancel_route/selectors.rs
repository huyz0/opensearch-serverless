//! Selector parsing for `POST /_tasks/_cancel`.

use std::borrow::Cow;

use oss_rest::{Exception, Request, RestError};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Group {
    #[default]
    Nodes,
    Parents,
    None,
}

impl Group {
    fn parse(value: Option<&str>) -> Result<Self, RestError> {
        match value {
            None | Some("nodes") => Ok(Self::Nodes),
            Some("parents") => Ok(Self::Parents),
            Some("none") => Ok(Self::None),
            // ALLOC: error path, one message including the supplied value.
            Some(other) => Err(RestError::illegal_argument(format!(
                "[group_by] must be one of [nodes], [parents] or [none] but was [{other}]"
            ))),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct TaskId {
    pub(super) node: String,
    pub(super) number: i64,
}

fn task_id(value: Option<&str>) -> Result<Option<TaskId>, RestError> {
    let Some(value) = value.filter(|s| !s.is_empty() && *s != "unset") else {
        return Ok(None);
    };
    // ALLOC: error path, one message including the supplied value.
    let malformed = || {
        Exception::new(
            "illegal_argument_exception",
            format!("malformed task id {value}"),
        )
    };
    let Some((node, text)) = value.split_once(':') else {
        return Err(RestError::exception(400, malformed()));
    };
    let number: i64 = text.parse().map_err(|_| {
        let cause = Exception::new(
            "number_format_exception",
            format!("For input string: \"{text}\""),
        );
        RestError::exception(400, malformed().caused_by(cause))
    })?;
    // ALLOC: one node identifier, bounded by the request target.
    Ok((number != -1).then(|| TaskId {
        node: node.to_owned(),
        number,
    }))
}

pub(super) struct Selection {
    pub(super) nodes: Option<String>,
    pub(super) actions: Option<String>,
    pub(super) task: Option<TaskId>,
    pub(super) parent: Option<TaskId>,
    pub(super) group: Group,
    pub(super) wait: bool,
}

impl Selection {
    pub(super) fn read(req: &Request<'_>) -> Result<Self, RestError> {
        let nodes = req.param("nodes").map(Cow::into_owned);
        let task = task_id(req.param("task_id").as_deref())?;
        let actions = req
            .param("actions")
            .filter(|s| !s.is_empty())
            .map(Cow::into_owned);
        let parent = task_id(req.param("parent_task_id").as_deref())?;
        let wait = match req.param("wait_for_completion").as_deref() {
            None | Some("false") => false,
            Some("") | Some("true") => true,
            // ALLOC: error path, one message including the supplied value.
            Some(other) => {
                return Err(RestError::illegal_argument(format!(
                    "Failed to parse value [{other}] as only [true] or [false] are allowed."
                )));
            }
        };
        req.check_query_params(&[])?;
        let group = Group::parse(req.param("group_by").as_deref())?;
        if task.is_some()
            && nodes
                .as_deref()
                .is_some_and(|list| list.split(',').any(|node| !node.is_empty()))
        {
            return Err(RestError::exception(
                400,
                Exception::new(
                    "action_request_validation_exception",
                    "Validation Failed: 1: task id cannot be used together with node ids;",
                ),
            ));
        }
        Ok(Self {
            nodes,
            actions,
            task,
            parent,
            group,
            wait,
        })
    }
}
