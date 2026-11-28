//! Identity, dual-transport session families (__Host- cookie + rotating rsa_/rsr_ bearer),
//! OIDC/SAML/Passkeys, and Origin CSRF enforcement (implemented in M1).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthTransport {
    Cookie,
    Bearer,
}
