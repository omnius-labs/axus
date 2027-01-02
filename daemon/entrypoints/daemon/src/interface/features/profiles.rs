use std::str::FromStr as _;

use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use axum_extra::extract::CookieJar;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use headers::Host;
use jiff::Timestamp;

use omnius_axus_engine::model::{FileRef, Profile, ProfileDraft, ProfileId, ProfileMessage, ProfileMessageBody};
use omnius_axus_interface::{apis::profiles as profiles_api, models};
use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::interface::{
    error::{ApiError, impl_from_api_error},
    server::ApiServer,
};

impl_from_api_error!(profiles_api::ListProfilesResponse {});
impl_from_api_error!(profiles_api::CreateProfileResponse {
    StatusCode::BAD_REQUEST => Status400_TheRequestIsMalformed,
});
impl_from_api_error!(profiles_api::GetProfileResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
});
impl_from_api_error!(profiles_api::UpdateProfileResponse {
    StatusCode::BAD_REQUEST => Status400_TheRequestIsMalformed,
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
    StatusCode::CONFLICT => Status409_TheRequestConflictsWithTheCurrentState,
});
impl_from_api_error!(profiles_api::ActivateProfileResponse {
    StatusCode::NOT_FOUND => Status404_TheResourceDoesNotExist,
});

/// Converts between the models of the REST contract and the Profile values of the engine.
struct ProfileModel;

impl ProfileModel {
    fn from_engine(profile: &Profile, active: bool) -> std::result::Result<models::Profile, ApiError> {
        Ok(models::Profile::new(
            profile.id().to_string(),
            active,
            i64::try_from(profile.version()).map_err(|error| ApiError::internal(&error))?,
            Self::timestamp(profile.updated_time())?,
            profile.trusted().iter().map(ToString::to_string).collect(),
            profile.blocked().iter().map(ToString::to_string).collect(),
            profile.file_refs().iter().map(Self::file_ref_from_engine).collect(),
            profile.messages().iter().map(Self::message_from_engine).collect::<std::result::Result<_, _>>()?,
        ))
    }

    fn summary_from_engine(profile: &Profile, active: bool) -> std::result::Result<models::ProfileSummary, ApiError> {
        Ok(models::ProfileSummary::new(profile.id().to_string(), active, Self::timestamp(profile.updated_time())?))
    }

    fn file_ref_from_engine(file_ref: &FileRef) -> models::FileRef {
        models::FileRef::new(file_ref.name.clone(), file_ref.hash.to_string())
    }

    fn message_from_engine(message: &ProfileMessage) -> std::result::Result<models::ProfileMessage, ApiError> {
        let mut model = models::ProfileMessage::new(Self::timestamp(message.posted_time)?);
        match &message.body {
            ProfileMessageBody::Inline { value } => model.body = Some(STANDARD.encode(value)),
            ProfileMessageBody::FileRef { value } => model.file_ref = Some(Self::file_ref_from_engine(value)),
        }
        Ok(model)
    }

    fn timestamp(seconds: i64) -> std::result::Result<Timestamp, ApiError> {
        Timestamp::from_second(seconds).map_err(|error| ApiError::internal(&error))
    }

    /// An ID that is not well formed names no Profile, so it is answered like an unknown one.
    fn id_to_engine(id: &str) -> std::result::Result<ProfileId, ApiError> {
        ProfileId::parse(id).map_err(|_| ApiError::not_found("no such profile"))
    }

    fn draft_to_engine(body: &models::UpdateProfileRequest) -> std::result::Result<ProfileDraft, ApiError> {
        Ok(ProfileDraft {
            trusted: body.trusted.iter().map(|id| ProfileId::parse(id)).collect::<std::result::Result<_, _>>()?,
            blocked: body.blocked.iter().map(|id| ProfileId::parse(id)).collect::<std::result::Result<_, _>>()?,
            file_refs: body.file_refs.iter().map(Self::file_ref_to_engine).collect::<std::result::Result<_, _>>()?,
            messages: body.messages.iter().map(Self::message_to_engine).collect::<std::result::Result<_, _>>()?,
        })
    }

    fn file_ref_to_engine(file_ref: &models::FileRef) -> std::result::Result<FileRef, ApiError> {
        Ok(FileRef {
            name: file_ref.name.clone(),
            hash: OmniHash::from_str(&file_ref.root_hash).map_err(|_| ApiError::invalid_request("the root hash of a file reference is invalid"))?,
        })
    }

    fn message_to_engine(message: &models::ProfileMessage) -> std::result::Result<ProfileMessage, ApiError> {
        let body = match (&message.body, &message.file_ref) {
            (Some(body), None) => ProfileMessageBody::Inline {
                value: STANDARD.decode(body).map_err(|_| ApiError::invalid_request("the body of a message is not base64"))?,
            },
            (None, Some(file_ref)) => ProfileMessageBody::FileRef {
                value: Self::file_ref_to_engine(file_ref)?,
            },
            _ => return Err(ApiError::invalid_request("a message carries either a body or a file reference")),
        };
        Ok(ProfileMessage {
            posted_time: message.posted_at.as_second(),
            body,
        })
    }
}

impl ApiServer {
    async fn profile_model(&self, profile: &Profile) -> std::result::Result<models::Profile, ApiError> {
        ProfileModel::from_engine(profile, self.is_active_profile(profile).await?)
    }

    async fn is_active_profile(&self, profile: &Profile) -> std::result::Result<bool, ApiError> {
        Ok(self.state.engine.profile.active_profile().await?.is_some_and(|active| active.id() == profile.id()))
    }

    async fn find_profile(&self, id: &str) -> std::result::Result<models::Profile, ApiError> {
        let id = ProfileModel::id_to_engine(id)?;
        let profile = self.state.engine.profile.get_profile(&id).await?.ok_or_else(|| ApiError::not_found("no such profile"))?;
        self.profile_model(&profile).await
    }
}

#[allow(unused_variables)]
#[async_trait]
impl profiles_api::Profiles for ApiServer {
    async fn list_profiles(&self, method: &Method, host: &Host, cookies: &CookieJar) -> std::result::Result<profiles_api::ListProfilesResponse, ()> {
        let result: std::result::Result<Vec<models::ProfileSummary>, ApiError> = async {
            let active = self.state.engine.profile.active_profile().await?;
            let profiles = self.state.engine.profile.list_profiles().await?;
            profiles
                .iter()
                .map(|profile| ProfileModel::summary_from_engine(profile, active.as_ref().is_some_and(|active| active.id() == profile.id())))
                .collect()
        }
        .await;
        Ok(match result {
            Ok(profiles) => profiles_api::ListProfilesResponse::Status200_ProfilesOfTheOwner(models::ProfileList::new(profiles)),
            Err(error) => error.into(),
        })
    }

    async fn create_profile(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        body: &models::CreateProfileRequest,
    ) -> std::result::Result<profiles_api::CreateProfileResponse, ()> {
        let result: std::result::Result<models::Profile, ApiError> = async {
            let profile = self.state.engine.profile.create_profile(&body.name).await?;
            self.profile_model(&profile).await
        }
        .await;
        Ok(match result {
            Ok(profile) => profiles_api::CreateProfileResponse::Status201_TheProfileIsCreated(profile),
            Err(error) => error.into(),
        })
    }

    async fn get_profile(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::GetProfilePathParams,
    ) -> std::result::Result<profiles_api::GetProfileResponse, ()> {
        Ok(match self.find_profile(&path_params.profile_id).await {
            Ok(profile) => profiles_api::GetProfileResponse::Status200_TheProfile(profile),
            Err(error) => error.into(),
        })
    }

    async fn update_profile(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::UpdateProfilePathParams,
        body: &models::UpdateProfileRequest,
    ) -> std::result::Result<profiles_api::UpdateProfileResponse, ()> {
        let result: std::result::Result<models::Profile, ApiError> = async {
            let id = ProfileModel::id_to_engine(&path_params.profile_id)?;
            let base_version = u64::try_from(body.version).map_err(|_| ApiError::invalid_request("the version must not be negative"))?;
            let draft = ProfileModel::draft_to_engine(body)?;
            let profile = self.state.engine.profile.update_profile(&id, base_version, draft).await?;
            self.profile_model(&profile).await
        }
        .await;
        Ok(match result {
            Ok(profile) => profiles_api::UpdateProfileResponse::Status200_TheProfileAfterTheUpdate(profile),
            Err(error) => error.into(),
        })
    }

    async fn activate_profile(
        &self,
        method: &Method,
        host: &Host,
        cookies: &CookieJar,
        path_params: &models::ActivateProfilePathParams,
    ) -> std::result::Result<profiles_api::ActivateProfileResponse, ()> {
        let result: std::result::Result<models::Profile, ApiError> = async {
            let id = ProfileModel::id_to_engine(&path_params.profile_id)?;
            self.state.engine.profile.activate_profile(&id).await?;
            self.find_profile(&path_params.profile_id).await
        }
        .await;
        Ok(match result {
            Ok(profile) => profiles_api::ActivateProfileResponse::Status200_TheActiveProfile(profile),
            Err(error) => error.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use http::StatusCode;
    use serde_json::json;
    use testresult::TestResult;

    use omnius_axus_engine::model::{Profile, ProfileId};
    use omnius_core_omnikit::generated::omni_hash::{OmniHash, OmniHashAlgorithmType};

    use crate::interface::test_support::TestDaemon;

    const PROFILES: &str = "/api/v1/profiles";

    #[tokio::test]
    async fn a_profile_is_created_activated_and_updated_with_all_its_lists() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let friend = ProfileId::new("friend", b"key of the friend")?;
        let root_hash = OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root").to_string();

        for name in ["", "no spaces", &"a".repeat(ProfileId::MAX_NAME_LENGTH + 1)] {
            let (status, _) = daemon.request_json("POST", PROFILES, &json!({"name": name})).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{name:?}");
        }
        let (status, created) = daemon.request_json("POST", PROFILES, &json!({"name": "work"})).await?;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(created["active"], false);
        let uri = format!("{PROFILES}/{}", created["id"].as_str().unwrap());

        let (status, _) = daemon.request("POST", &format!("{uri}/activate"), Body::empty()).await?;
        assert_eq!(status, StatusCode::OK);
        let (_, list) = daemon.get_json(PROFILES).await?;
        let active: Vec<_> = list["profiles"].as_array().unwrap().iter().filter(|profile| profile["active"] == true).collect();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0]["id"], created["id"]);

        let update = json!({
            "version": created["version"],
            "trusted": [friend.as_str()],
            "blocked": [],
            "fileRefs": [{"name": "a.txt", "rootHash": root_hash}],
            "messages": [
                {"postedAt": "2027-01-01T00:00:00Z", "body": "aGVsbG8="},
                {"postedAt": "2027-01-01T00:00:01Z", "fileRef": {"name": "long.txt", "rootHash": root_hash}},
            ],
        });
        let (status, updated) = daemon.request_json("PUT", &uri, &update).await?;
        assert_eq!(status, StatusCode::OK, "{updated}");
        for list in ["trusted", "blocked", "fileRefs", "messages"] {
            assert_eq!(updated[list], update[list], "{list}");
        }

        let (status, _) = daemon.request_json("PUT", &uri, &update).await?;
        assert_eq!(status, StatusCode::CONFLICT, "the version is stale");
        assert_eq!(daemon.get_json(&uri).await?, (StatusCode::OK, updated));
        daemon.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_profile_update_that_cannot_be_signed_is_a_bad_request() -> TestResult {
        let daemon = TestDaemon::start().await?;
        let (_, list) = daemon.get_json(PROFILES).await?;
        let own = list["profiles"][0]["id"].as_str().unwrap();
        let uri = format!("{PROFILES}/{own}");
        let friend = ProfileId::new("friend", b"key of the friend")?.to_string();
        let too_many: Vec<_> = (0..=Profile::MAX_TRUSTED).map(|_| friend.as_str()).collect();

        for (name, trusted, blocked, messages) in [
            ("malformed ID", json!(["friend"]), json!([]), json!([])),
            ("own ID", json!([own]), json!([]), json!([])),
            ("both lists", json!([friend]), json!([friend]), json!([])),
            ("too many entries", json!(too_many), json!([]), json!([])),
            ("empty message", json!([]), json!([]), json!([{"postedAt": "2027-01-01T00:00:00Z"}])),
            ("not base64", json!([]), json!([]), json!([{"postedAt": "2027-01-01T00:00:00Z", "body": "?"}])),
        ] {
            let update = json!({"version": 1, "trusted": trusted, "blocked": blocked, "fileRefs": [], "messages": messages});
            let (status, _) = daemon.request_json("PUT", &uri, &update).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
        }
        let (_, unchanged) = daemon.get_json(&uri).await?;
        assert_eq!(unchanged["version"], 1);

        let update = json!({"version": 1, "trusted": [], "blocked": [], "fileRefs": [], "messages": []});
        for id in ["unknown", &friend] {
            let uri = format!("{PROFILES}/{id}");
            let (read, _) = daemon.get_json(&uri).await?;
            let (updated, _) = daemon.request_json("PUT", &uri, &update).await?;
            let (activated, _) = daemon.request("POST", &format!("{uri}/activate"), Body::empty()).await?;
            assert_eq!([read, updated, activated], [StatusCode::NOT_FOUND; 3], "{id}");
        }
        daemon.stop().await;
        Ok(())
    }
}
