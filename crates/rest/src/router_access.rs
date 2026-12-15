//! Access checks installed when building a router.
use super::*;
impl Router {
    /// Install an additional request lifetime check.
    pub fn set_request_gate(&mut self, gate: Arc<dyn crate::RequestGate>) {
        self.request_gate = Some(gate);
    }

    /// Use the deployment policy in place of the inherited route policy.
    /// Authenticate against the same deployment that issued the permit.
    ///
    /// This drops the route authorizer, so only a managed branch child may
    /// call it: `scripts/check-deployment-policy.py` refuses any other caller.
    pub fn set_deployment_policy<T: Guard + crate::RequestGate + 'static>(&mut self, gate: Arc<T>) {
        self.guard = Some(gate.clone());
        self.authorizer = None;
        self.set_request_gate(gate);
    }

    /// Install a deployment availability check for request admission and
    /// each buffered HTTP response write. The normal router has no callback.
    pub fn set_serving_check(&mut self, check: Arc<dyn Fn() -> bool + Send + Sync>) {
        self.serving = Some(check);
    }

    /// Puts `guard` in front of every request this router serves.
    #[must_use]
    pub fn with_guard(mut self, guard: Arc<dyn Guard>) -> Self {
        self.guard = Some(guard);
        self
    }

    /// Accepts a client-certificate subject from a front that holds `secret`.
    #[must_use]
    pub fn with_trusted_subject(mut self, secret: crate::trusted::TrustedSecret) -> Self {
        self.trusted = Some(secret);
        self
    }

    /// The secret a front must present, if one is set.
    pub(crate) fn trusted(&self) -> Option<&crate::trusted::TrustedSecret> {
        self.trusted.as_ref()
    }

    /// Puts `authorizer` between finding a route and running it.
    #[must_use]
    pub fn with_authorizer(mut self, authorizer: Arc<dyn Authorizer>) -> Self {
        self.authorizer = Some(authorizer);
        self
    }
}
