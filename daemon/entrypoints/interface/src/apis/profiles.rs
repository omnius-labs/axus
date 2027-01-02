use async_trait::async_trait;
use axum::extract::*;
use axum_extra::extract::CookieJar;
use bytes::Bytes;
use headers::Host;
use http::Method;
use serde::{Deserialize, Serialize};

use crate::{models, types::*};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum ActivateProfileResponse {
    /// The active Profile.
    Status200_TheActiveProfile(models::Profile),
    /// The resource does not exist.
    Status404_TheResourceDoesNotExist(models::ErrorResponse),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum CreateProfileResponse {
    /// The Profile is created.
    Status201_TheProfileIsCreated(models::Profile),
    /// The request is malformed.
    Status400_TheRequestIsMalformed(models::ErrorResponse),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum GetProfileResponse {
    /// The Profile.
    Status200_TheProfile(models::Profile),
    /// The resource does not exist.
    Status404_TheResourceDoesNotExist(models::ErrorResponse),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum ListProfilesResponse {
    /// Profiles of the owner, oldest first.
    Status200_ProfilesOfTheOwner(models::ProfileList),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[must_use]
#[allow(clippy::large_enum_variant)]
pub enum UpdateProfileResponse {
    /// The Profile after the update.
    Status200_TheProfileAfterTheUpdate(models::Profile),
    /// The request is malformed.
    Status400_TheRequestIsMalformed(models::ErrorResponse),
    /// The resource does not exist.
    Status404_TheResourceDoesNotExist(models::ErrorResponse),
    /// The request conflicts with the current state.
    Status409_TheRequestConflictsWithTheCurrentState(models::ErrorResponse),
    /// Internal server error.
    Status500_InternalServerError(models::ErrorResponse),
}

/// Profiles
#[async_trait]
#[allow(clippy::ptr_arg)]
pub trait Profiles<E: std::fmt::Debug + Send + Sync + 'static = ()>: super::ErrorHandler<E> {
    /// Make a Profile the active one.
    ///
    /// ActivateProfile - POST /api/v1/profiles/{profileId}/activate
    async fn activate_profile(&self, method: &Method, host: &Host, cookies: &CookieJar, path_params: &models::ActivateProfilePathParams) -> Result<ActivateProfileResponse, E>;

    /// Create a Profile.
    ///
    /// CreateProfile - POST /api/v1/profiles
    async fn create_profile(&self, method: &Method, host: &Host, cookies: &CookieJar, body: &models::CreateProfileRequest) -> Result<CreateProfileResponse, E>;

    /// Get one of the owner's Profiles.
    ///
    /// GetProfile - GET /api/v1/profiles/{profileId}
    async fn get_profile(&self, method: &Method, host: &Host, cookies: &CookieJar, path_params: &models::GetProfilePathParams) -> Result<GetProfileResponse, E>;

    /// List the owner's Profiles.
    ///
    /// ListProfiles - GET /api/v1/profiles
    async fn list_profiles(&self, method: &Method, host: &Host, cookies: &CookieJar) -> Result<ListProfilesResponse, E>;

    /// Replace the lists of a Profile.
    ///
    /// UpdateProfile - PUT /api/v1/profiles/{profileId}
    async fn update_profile(
        &self,

        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::UpdateProfilePathParams,
        body: &models::UpdateProfileRequest,
    ) -> Result<UpdateProfileResponse, E>;
}
