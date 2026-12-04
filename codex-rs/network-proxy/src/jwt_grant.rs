use anyhow::Result;
use std::convert::Infallible;
use std::future::Future;

/// An authorization grant for a managed proxy.
pub struct JwtBearerGrant(Infallible);

impl JwtBearerGrant {
    pub fn new<F, Fut>(
        _initial_token: &str,
        _disclosed_claims: Vec<String>,
        _refresh: F,
    ) -> Result<Self>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<String>> + Send + 'static,
    {
        Err(crate::managed_proxy_unsupported().into())
    }

    pub fn alias(&self) -> &str {
        match self.0 {}
    }

    pub fn invalidate_access_token(&self) {
        match self.0 {}
    }

    pub fn revoke(&self) {
        match self.0 {}
    }
}
