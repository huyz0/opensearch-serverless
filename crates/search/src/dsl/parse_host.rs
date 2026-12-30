//! What a request lends the parse of its body.

use crate::dsl::error::DslError;
use crate::failure::Failure;

/// What a request lends its parse: its memory reservation, charged for
/// what a query decodes or reads while it is parsed (a `wrapper` query's
/// held source, a `terms` lookup's document), and the document reads a
/// `terms` lookup makes.
pub trait ParseHost {
    /// Reserves `bytes` more, or refuses with the failure to answer.
    ///
    /// # Errors
    ///
    /// The reservation's refusal, as the request answers it.
    fn reserve(&mut self, bytes: usize) -> Result<(), DslError>;

    /// Gives back `bytes` of what [`ParseHost::reserve`] took.
    fn release(&mut self, bytes: usize);

    /// The `_source` of document `id` of `index`, read as a realtime get
    /// with `routing` reads it; `None` when there is no such document. A
    /// host that reads no documents refuses.
    ///
    /// # Errors
    ///
    /// The get's failure, or the refusal of a host that reads none.
    fn fetch_source(
        &mut self,
        index: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<Vec<u8>>, DslError> {
        let _ = (index, id, routing);
        Err(DslError::unsupported("the [terms] lookup here"))
    }

    /// [`ParseHost::fetch_source`] with the document's version.
    ///
    /// # Errors
    ///
    /// As [`ParseHost::fetch_source`].
    fn fetch_document(
        &mut self,
        index: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<(Vec<u8>, i64)>, DslError> {
        let _ = (index, id, routing);
        Err(DslError::unsupported(
            "percolating an indexed document here",
        ))
    }

    /// Refuses the request with `failure`, answered with HTTP `status`.
    fn refuse(&mut self, status: u16, failure: Failure) -> DslError {
        let _ = status;
        DslError::Failure(failure)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host that only reserves: the defaults a host without document
    /// reads keeps.
    struct Plain;

    impl ParseHost for Plain {
        fn reserve(&mut self, _: usize) -> Result<(), DslError> {
            Ok(())
        }

        fn release(&mut self, _: usize) {}
    }

    #[test]
    fn a_host_that_reads_no_documents_refuses_lookups_and_answers_its_failure() {
        let mut host = Plain;
        host.reserve(1).unwrap();
        host.release(1);
        assert_eq!(
            host.fetch_source("i", "1", Some("r")),
            Err(DslError::unsupported("the [terms] lookup here"))
        );
        assert_eq!(
            host.fetch_document("i", "1", None),
            Err(DslError::unsupported(
                "percolating an indexed document here"
            ))
        );
        let failure = Failure::plain("x_exception", "why");
        assert_eq!(
            host.refuse(429, failure.clone()),
            DslError::Failure(failure)
        );
    }
}
