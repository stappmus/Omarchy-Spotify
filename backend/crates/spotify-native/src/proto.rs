//! Minimal hand-written `prost` protobuf definitions for only the Spotify
//! messages actually used by Omarchy Spotify.

pub mod keyexchange {
    use prost::Message;

    pub const PRODUCT_CLIENT: i32 = 0;
    pub const PRODUCT_FLAG_NONE: i32 = 0;
    pub const CRYPTO_SUITE_SHANNON: i32 = 0;

    pub const PLATFORM_LINUX_X86: i32 = 2;
    pub const PLATFORM_LINUX_X86_64: i32 = 8;
    pub const PLATFORM_LINUX_ARM: i32 = 17;

    pub const ERR_TRY_ANOTHER_AP: i32 = 2;
    pub const ERR_PREMIUM_REQUIRED: i32 = 11;
    pub const ERR_BAD_CREDENTIALS: i32 = 12;
    pub const ERR_COULD_NOT_VALIDATE: i32 = 13;

    #[derive(Clone, PartialEq, Message)]
    pub struct ClientHello {
        #[prost(message, optional, tag = "10")]
        pub build_info: Option<BuildInfo>,
        #[prost(int32, repeated, packed = "false", tag = "30")]
        pub cryptosuites_supported: Vec<i32>,
        #[prost(message, optional, tag = "50")]
        pub login_crypto_hello: Option<LoginCryptoHelloUnion>,
        #[prost(bytes = "vec", optional, tag = "60")]
        pub client_nonce: Option<Vec<u8>>,
        #[prost(bytes = "vec", optional, tag = "70")]
        pub padding: Option<Vec<u8>>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct BuildInfo {
        #[prost(int32, optional, tag = "10")]
        pub product: Option<i32>,
        #[prost(int32, repeated, packed = "false", tag = "20")]
        pub product_flags: Vec<i32>,
        #[prost(int32, optional, tag = "30")]
        pub platform: Option<i32>,
        #[prost(uint64, optional, tag = "40")]
        pub version: Option<u64>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct LoginCryptoHelloUnion {
        #[prost(message, optional, tag = "10")]
        pub diffie_hellman: Option<LoginCryptoDiffieHellmanHello>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct LoginCryptoDiffieHellmanHello {
        #[prost(bytes = "vec", optional, tag = "10")]
        pub gc: Option<Vec<u8>>,
        #[prost(uint32, optional, tag = "20")]
        pub server_keys_known: Option<u32>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ApResponseMessage {
        #[prost(message, optional, tag = "10")]
        pub challenge: Option<ApChallenge>,
        #[prost(message, optional, tag = "30")]
        pub login_failed: Option<ApLoginFailed>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ApChallenge {
        #[prost(message, optional, tag = "10")]
        pub login_crypto_challenge: Option<LoginCryptoChallengeUnion>,
        #[prost(bytes = "vec", optional, tag = "50")]
        pub server_nonce: Option<Vec<u8>>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct LoginCryptoChallengeUnion {
        #[prost(message, optional, tag = "10")]
        pub diffie_hellman: Option<LoginCryptoDiffieHellmanChallenge>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct LoginCryptoDiffieHellmanChallenge {
        #[prost(bytes = "vec", optional, tag = "10")]
        pub gs: Option<Vec<u8>>,
        #[prost(int32, optional, tag = "20")]
        pub server_signature_key: Option<i32>,
        #[prost(bytes = "vec", optional, tag = "30")]
        pub gs_signature: Option<Vec<u8>>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ApLoginFailed {
        #[prost(int32, optional, tag = "10")]
        pub error_code: Option<i32>,
        #[prost(int32, optional, tag = "20")]
        pub retry_delay: Option<i32>,
        #[prost(string, optional, tag = "40")]
        pub error_description: Option<String>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ClientResponsePlaintext {
        #[prost(message, optional, tag = "10")]
        pub login_crypto_response: Option<LoginCryptoResponseUnion>,
        #[prost(message, optional, tag = "20")]
        pub pow_response: Option<EmptyMessage>,
        #[prost(message, optional, tag = "30")]
        pub crypto_response: Option<EmptyMessage>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct LoginCryptoResponseUnion {
        #[prost(message, optional, tag = "10")]
        pub diffie_hellman: Option<LoginCryptoDiffieHellmanResponse>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct LoginCryptoDiffieHellmanResponse {
        #[prost(bytes = "vec", optional, tag = "10")]
        pub hmac: Option<Vec<u8>>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct EmptyMessage {}
}

pub mod auth {
    use prost::Message;

    pub const AUTH_STORED_SPOTIFY_CREDENTIALS: i32 = 1;
    pub const AUTH_SPOTIFY_TOKEN: i32 = 3;

    pub const CPU_UNKNOWN: i32 = 0;
    pub const CPU_X86: i32 = 1;
    pub const CPU_X86_64: i32 = 2;
    pub const CPU_ARM: i32 = 5;

    pub const OS_LINUX: i32 = 5;

    #[derive(Clone, PartialEq, Message)]
    pub struct ClientResponseEncrypted {
        #[prost(message, optional, tag = "10")]
        pub login_credentials: Option<LoginCredentials>,
        #[prost(message, optional, tag = "50")]
        pub system_info: Option<SystemInfo>,
        #[prost(string, optional, tag = "70")]
        pub version_string: Option<String>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct LoginCredentials {
        #[prost(string, optional, tag = "10")]
        pub username: Option<String>,
        #[prost(int32, optional, tag = "20")]
        pub typ: Option<i32>,
        #[prost(bytes = "vec", optional, tag = "30")]
        pub auth_data: Option<Vec<u8>>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct SystemInfo {
        #[prost(int32, optional, tag = "10")]
        pub cpu_family: Option<i32>,
        #[prost(int32, optional, tag = "60")]
        pub os: Option<i32>,
        #[prost(string, optional, tag = "90")]
        pub system_information_string: Option<String>,
        #[prost(string, optional, tag = "100")]
        pub device_id: Option<String>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ApWelcome {
        #[prost(string, optional, tag = "10")]
        pub canonical_username: Option<String>,
        #[prost(int32, optional, tag = "30")]
        pub reusable_auth_credentials_type: Option<i32>,
        #[prost(bytes = "vec", optional, tag = "40")]
        pub reusable_auth_credentials: Option<Vec<u8>>,
    }
}

pub mod login5 {
    use prost::Message;

    pub const LOGIN_ERR_INVALID_CREDENTIALS: i32 = 1;
    pub const LOGIN_ERR_TIMEOUT: i32 = 4;
    pub const LOGIN_ERR_TOO_MANY_ATTEMPTS: i32 = 6;

    #[derive(Clone, PartialEq, Message)]
    pub struct ClientInfo {
        #[prost(string, tag = "1")]
        pub client_id: String,
        #[prost(string, tag = "2")]
        pub device_id: String,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct StoredCredential {
        #[prost(string, tag = "1")]
        pub username: String,
        #[prost(bytes = "vec", tag = "2")]
        pub data: Vec<u8>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ProtoDuration {
        #[prost(int64, tag = "1")]
        pub seconds: i64,
        #[prost(int32, tag = "2")]
        pub nanos: i32,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct HashcashChallenge {
        #[prost(bytes = "vec", tag = "1")]
        pub prefix: Vec<u8>,
        #[prost(int32, tag = "2")]
        pub length: i32,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct HashcashSolution {
        #[prost(bytes = "vec", tag = "1")]
        pub suffix: Vec<u8>,
        #[prost(message, optional, tag = "2")]
        pub duration: Option<ProtoDuration>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Challenge {
        #[prost(message, optional, tag = "1")]
        pub hashcash: Option<HashcashChallenge>,
        #[prost(bytes = "vec", optional, tag = "2")]
        pub code: Option<Vec<u8>>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Challenges {
        #[prost(message, repeated, tag = "1")]
        pub challenges: Vec<Challenge>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ChallengeSolution {
        #[prost(message, optional, tag = "1")]
        pub hashcash: Option<HashcashSolution>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ChallengeSolutions {
        #[prost(message, repeated, tag = "1")]
        pub solutions: Vec<ChallengeSolution>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct LoginRequest {
        #[prost(message, optional, tag = "1")]
        pub client_info: Option<ClientInfo>,
        #[prost(bytes = "vec", tag = "2")]
        pub login_context: Vec<u8>,
        #[prost(message, optional, tag = "3")]
        pub challenge_solutions: Option<ChallengeSolutions>,
        #[prost(message, optional, tag = "100")]
        pub stored_credential: Option<StoredCredential>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct LoginOk {
        #[prost(string, tag = "1")]
        pub username: String,
        #[prost(string, tag = "2")]
        pub access_token: String,
        #[prost(bytes = "vec", tag = "3")]
        pub stored_credential: Vec<u8>,
        #[prost(int32, tag = "4")]
        pub access_token_expires_in: i32,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct LoginResponse {
        #[prost(message, optional, tag = "1")]
        pub ok: Option<LoginOk>,
        #[prost(int32, optional, tag = "2")]
        pub error: Option<i32>,
        #[prost(message, optional, tag = "3")]
        pub challenges: Option<Challenges>,
        #[prost(bytes = "vec", tag = "5")]
        pub login_context: Vec<u8>,
    }
}

pub mod clienttoken {
    use prost::Message;

    pub const REQ_CLIENT_DATA: i32 = 1;
    pub const REQ_CHALLENGE_ANSWERS: i32 = 2;
    pub const RESP_GRANTED_TOKEN: i32 = 1;
    pub const RESP_CHALLENGES: i32 = 2;
    pub const CHALLENGE_HASH_CASH: i32 = 3;

    #[derive(Clone, PartialEq, Message)]
    pub struct NativeDesktopLinuxData {
        #[prost(string, tag = "1")]
        pub system_name: String,
        #[prost(string, tag = "2")]
        pub system_release: String,
        #[prost(string, tag = "3")]
        pub system_version: String,
        #[prost(string, tag = "4")]
        pub hardware: String,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct PlatformSpecificData {
        #[prost(message, optional, tag = "5")]
        pub desktop_linux: Option<NativeDesktopLinuxData>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ConnectivitySdkData {
        #[prost(message, optional, tag = "1")]
        pub platform_specific_data: Option<PlatformSpecificData>,
        #[prost(string, tag = "2")]
        pub device_id: String,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ClientDataRequest {
        #[prost(string, tag = "1")]
        pub client_version: String,
        #[prost(string, tag = "2")]
        pub client_id: String,
        #[prost(message, optional, tag = "3")]
        pub connectivity_sdk_data: Option<ConnectivitySdkData>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct HashCashAnswer {
        #[prost(string, tag = "1")]
        pub suffix: String,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ChallengeAnswer {
        #[prost(int32, tag = "1")]
        pub challenge_type: i32,
        #[prost(message, optional, tag = "4")]
        pub hash_cash: Option<HashCashAnswer>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ChallengeAnswersRequest {
        #[prost(string, tag = "1")]
        pub state: String,
        #[prost(message, repeated, tag = "2")]
        pub answers: Vec<ChallengeAnswer>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ClientTokenRequest {
        #[prost(int32, tag = "1")]
        pub request_type: i32,
        #[prost(message, optional, tag = "2")]
        pub client_data: Option<ClientDataRequest>,
        #[prost(message, optional, tag = "3")]
        pub challenge_answers: Option<ChallengeAnswersRequest>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct GrantedTokenResponse {
        #[prost(string, tag = "1")]
        pub token: String,
        #[prost(int32, tag = "2")]
        pub expires_after_seconds: i32,
        #[prost(int32, tag = "3")]
        pub refresh_after_seconds: i32,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct HashCashParameters {
        #[prost(int32, tag = "1")]
        pub length: i32,
        #[prost(string, tag = "2")]
        pub prefix: String,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Challenge {
        #[prost(int32, tag = "1")]
        pub r#type: i32,
        #[prost(message, optional, tag = "4")]
        pub evaluate_hashcash_parameters: Option<HashCashParameters>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ChallengesResponse {
        #[prost(string, tag = "1")]
        pub state: String,
        #[prost(message, repeated, tag = "2")]
        pub challenges: Vec<Challenge>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ClientTokenResponse {
        #[prost(int32, tag = "1")]
        pub response_type: i32,
        #[prost(message, optional, tag = "2")]
        pub granted_token: Option<GrantedTokenResponse>,
        #[prost(message, optional, tag = "3")]
        pub challenges: Option<ChallengesResponse>,
    }
}

pub mod metadata {
    use prost::Message;

    pub const EXT_ARTIST_V4: i32 = 8;
    pub const EXT_ALBUM_V4: i32 = 9;
    pub const EXT_TRACK_V4: i32 = 10;
    pub const EXT_SHOW_V4: i32 = 11;
    pub const EXT_EPISODE_V4: i32 = 12;

    pub const FMT_OGG_VORBIS_96: i32 = 0;
    pub const FMT_OGG_VORBIS_160: i32 = 1;
    pub const FMT_OGG_VORBIS_320: i32 = 2;
    pub const FMT_MP3_256: i32 = 3;
    pub const FMT_MP3_320: i32 = 4;
    pub const FMT_MP3_160: i32 = 5;
    pub const FMT_MP3_96: i32 = 6;
    pub const FMT_MP3_160_ENC: i32 = 7;

    #[derive(Clone, PartialEq, Message)]
    pub struct ExtensionQuery {
        #[prost(int32, tag = "1")]
        pub extension_kind: i32,
        #[prost(string, tag = "2")]
        pub etag: String,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct EntityRequest {
        #[prost(string, tag = "1")]
        pub entity_uri: String,
        #[prost(message, repeated, tag = "2")]
        pub query: Vec<ExtensionQuery>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct BatchedEntityRequest {
        #[prost(message, repeated, tag = "2")]
        pub entity_request: Vec<EntityRequest>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct AnyMessage {
        #[prost(string, tag = "1")]
        pub type_url: String,
        #[prost(bytes = "vec", tag = "2")]
        pub value: Vec<u8>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct EntityExtensionData {
        #[prost(string, tag = "2")]
        pub entity_uri: String,
        #[prost(message, optional, tag = "3")]
        pub extension_data: Option<AnyMessage>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct EntityExtensionDataArray {
        #[prost(int32, tag = "2")]
        pub extension_kind: i32,
        #[prost(message, repeated, tag = "3")]
        pub extension_data: Vec<EntityExtensionData>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct BatchedExtensionResponse {
        #[prost(message, repeated, tag = "2")]
        pub extended_metadata: Vec<EntityExtensionDataArray>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Image {
        #[prost(bytes = "vec", optional, tag = "1")]
        pub file_id: Option<Vec<u8>>,
        #[prost(int32, optional, tag = "2")]
        pub size: Option<i32>,
        #[prost(sint32, optional, tag = "3")]
        pub width: Option<i32>,
        #[prost(sint32, optional, tag = "4")]
        pub height: Option<i32>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ImageGroup {
        #[prost(message, repeated, tag = "1")]
        pub image: Vec<Image>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Date {
        #[prost(sint32, optional, tag = "1")]
        pub year: Option<i32>,
        #[prost(sint32, optional, tag = "2")]
        pub month: Option<i32>,
        #[prost(sint32, optional, tag = "3")]
        pub day: Option<i32>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct AudioFile {
        #[prost(bytes = "vec", optional, tag = "1")]
        pub file_id: Option<Vec<u8>>,
        #[prost(int32, optional, tag = "2")]
        pub format: Option<i32>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Disc {
        #[prost(sint32, optional, tag = "1")]
        pub number: Option<i32>,
        #[prost(string, optional, tag = "2")]
        pub name: Option<String>,
        #[prost(message, repeated, tag = "3")]
        pub track: Vec<Track>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct TopTracks {
        #[prost(string, optional, tag = "1")]
        pub country: Option<String>,
        #[prost(message, repeated, tag = "2")]
        pub track: Vec<Track>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct AlbumGroup {
        #[prost(message, repeated, tag = "1")]
        pub album: Vec<Album>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Artist {
        #[prost(bytes = "vec", optional, tag = "1")]
        pub gid: Option<Vec<u8>>,
        #[prost(string, optional, tag = "2")]
        pub name: Option<String>,
        #[prost(message, repeated, tag = "4")]
        pub top_track: Vec<TopTracks>,
        #[prost(message, repeated, tag = "5")]
        pub album_group: Vec<AlbumGroup>,
        #[prost(message, repeated, tag = "6")]
        pub single_group: Vec<AlbumGroup>,
        #[prost(message, repeated, tag = "7")]
        pub compilation_group: Vec<AlbumGroup>,
        #[prost(message, repeated, tag = "11")]
        pub portrait: Vec<Image>,
        #[prost(message, optional, tag = "17")]
        pub portrait_group: Option<ImageGroup>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Album {
        #[prost(bytes = "vec", optional, tag = "1")]
        pub gid: Option<Vec<u8>>,
        #[prost(string, optional, tag = "2")]
        pub name: Option<String>,
        #[prost(message, repeated, tag = "3")]
        pub artist: Vec<Artist>,
        #[prost(message, optional, tag = "6")]
        pub date: Option<Date>,
        #[prost(message, repeated, tag = "9")]
        pub cover: Vec<Image>,
        #[prost(message, repeated, tag = "11")]
        pub disc: Vec<Disc>,
        #[prost(message, optional, tag = "17")]
        pub cover_group: Option<ImageGroup>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Track {
        #[prost(bytes = "vec", optional, tag = "1")]
        pub gid: Option<Vec<u8>>,
        #[prost(string, optional, tag = "2")]
        pub name: Option<String>,
        #[prost(message, optional, tag = "3")]
        pub album: Option<Album>,
        #[prost(message, repeated, tag = "4")]
        pub artist: Vec<Artist>,
        #[prost(sint32, optional, tag = "5")]
        pub number: Option<i32>,
        #[prost(sint32, optional, tag = "6")]
        pub disc_number: Option<i32>,
        #[prost(sint32, optional, tag = "7")]
        pub duration: Option<i32>,
        #[prost(bool, optional, tag = "9")]
        pub explicit: Option<bool>,
        #[prost(message, repeated, tag = "12")]
        pub file: Vec<AudioFile>,
        #[prost(message, repeated, tag = "13")]
        pub alternative: Vec<Track>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Show {
        #[prost(bytes = "vec", optional, tag = "1")]
        pub gid: Option<Vec<u8>>,
        #[prost(string, optional, tag = "2")]
        pub name: Option<String>,
        #[prost(string, optional, tag = "64")]
        pub description: Option<String>,
        #[prost(string, optional, tag = "66")]
        pub publisher: Option<String>,
        #[prost(bool, optional, tag = "68")]
        pub explicit: Option<bool>,
        #[prost(message, optional, tag = "69")]
        pub cover_image: Option<ImageGroup>,
        #[prost(message, repeated, tag = "70")]
        pub episode: Vec<Episode>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Episode {
        #[prost(bytes = "vec", optional, tag = "1")]
        pub gid: Option<Vec<u8>>,
        #[prost(string, optional, tag = "2")]
        pub name: Option<String>,
        #[prost(sint32, optional, tag = "7")]
        pub duration: Option<i32>,
        #[prost(message, repeated, tag = "12")]
        pub audio: Vec<AudioFile>,
        #[prost(string, optional, tag = "64")]
        pub description: Option<String>,
        #[prost(message, optional, tag = "66")]
        pub publish_time: Option<Date>,
        #[prost(message, optional, tag = "68")]
        pub cover_image: Option<ImageGroup>,
        #[prost(bool, optional, tag = "70")]
        pub explicit: Option<bool>,
        #[prost(message, optional, tag = "71")]
        pub show: Option<Show>,
    }
}

pub mod playlist4 {
    use prost::Message;

    pub const OP_ADD: i32 = 2;
    pub const OP_REM: i32 = 3;
    pub const OP_MOV: i32 = 4;
    pub const OP_UPDATE_LIST_ATTRIBUTES: i32 = 6;

    #[derive(Clone, PartialEq, Message)]
    pub struct Item {
        #[prost(string, optional, tag = "1")]
        pub uri: Option<String>,
        #[prost(message, optional, tag = "2")]
        pub attributes: Option<ItemAttributes>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ItemAttributes {
        #[prost(string, optional, tag = "1")]
        pub added_by: Option<String>,
        #[prost(int64, optional, tag = "2")]
        pub timestamp: Option<i64>,
        #[prost(bool, optional, tag = "10")]
        pub public: Option<bool>,
        #[prost(bytes = "vec", optional, tag = "12")]
        pub item_id: Option<Vec<u8>>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct PictureSize {
        #[prost(string, optional, tag = "1")]
        pub target_name: Option<String>,
        #[prost(string, optional, tag = "2")]
        pub url: Option<String>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ListAttributes {
        #[prost(string, optional, tag = "1")]
        pub name: Option<String>,
        #[prost(string, optional, tag = "2")]
        pub description: Option<String>,
        #[prost(bytes = "vec", optional, tag = "3")]
        pub picture: Option<Vec<u8>>,
        #[prost(bool, optional, tag = "4")]
        pub collaborative: Option<bool>,
        #[prost(message, repeated, tag = "13")]
        pub picture_size: Vec<PictureSize>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct MetaItem {
        #[prost(bytes = "vec", optional, tag = "1")]
        pub revision: Option<Vec<u8>>,
        #[prost(message, optional, tag = "2")]
        pub attributes: Option<ListAttributes>,
        #[prost(int32, optional, tag = "3")]
        pub length: Option<i32>,
        #[prost(int64, optional, tag = "4")]
        pub timestamp: Option<i64>,
        #[prost(string, optional, tag = "5")]
        pub owner_username: Option<String>,
        #[prost(sint32, optional, tag = "9")]
        pub status_code: Option<i32>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ListItems {
        #[prost(int32, optional, tag = "1")]
        pub pos: Option<i32>,
        #[prost(bool, optional, tag = "2")]
        pub truncated: Option<bool>,
        #[prost(message, repeated, tag = "3")]
        pub items: Vec<Item>,
        #[prost(message, repeated, tag = "4")]
        pub meta_items: Vec<MetaItem>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Add {
        #[prost(int32, optional, tag = "1")]
        pub from_index: Option<i32>,
        #[prost(message, repeated, tag = "2")]
        pub items: Vec<Item>,
        #[prost(bool, optional, tag = "4")]
        pub add_last: Option<bool>,
        #[prost(bool, optional, tag = "5")]
        pub add_first: Option<bool>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Rem {
        #[prost(int32, optional, tag = "1")]
        pub from_index: Option<i32>,
        #[prost(int32, optional, tag = "2")]
        pub length: Option<i32>,
        #[prost(message, repeated, tag = "3")]
        pub items: Vec<Item>,
        #[prost(bool, optional, tag = "7")]
        pub items_as_key: Option<bool>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Mov {
        #[prost(int32, optional, tag = "1")]
        pub from_index: Option<i32>,
        #[prost(int32, optional, tag = "2")]
        pub length: Option<i32>,
        #[prost(int32, optional, tag = "3")]
        pub to_index: Option<i32>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ListAttributesPartialState {
        #[prost(message, optional, tag = "1")]
        pub values: Option<ListAttributes>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct UpdateListAttributes {
        #[prost(message, optional, tag = "1")]
        pub new_attributes: Option<ListAttributesPartialState>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Op {
        #[prost(int32, optional, tag = "1")]
        pub kind: Option<i32>,
        #[prost(message, optional, tag = "2")]
        pub add: Option<Add>,
        #[prost(message, optional, tag = "3")]
        pub rem: Option<Rem>,
        #[prost(message, optional, tag = "4")]
        pub mov: Option<Mov>,
        #[prost(message, optional, tag = "6")]
        pub update_list_attributes: Option<UpdateListAttributes>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ChangeInfo {
        #[prost(string, optional, tag = "1")]
        pub user: Option<String>,
        #[prost(int64, optional, tag = "2")]
        pub timestamp: Option<i64>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Delta {
        #[prost(bytes = "vec", optional, tag = "1")]
        pub base_version: Option<Vec<u8>>,
        #[prost(message, repeated, tag = "2")]
        pub ops: Vec<Op>,
        #[prost(message, optional, tag = "4")]
        pub info: Option<ChangeInfo>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ListChanges {
        #[prost(bytes = "vec", optional, tag = "1")]
        pub base_revision: Option<Vec<u8>>,
        #[prost(message, repeated, tag = "2")]
        pub deltas: Vec<Delta>,
        #[prost(bool, optional, tag = "3")]
        pub want_resulting_revisions: Option<bool>,
        #[prost(bool, optional, tag = "4")]
        pub want_sync_result: Option<bool>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct SelectedListContent {
        #[prost(bytes = "vec", optional, tag = "1")]
        pub revision: Option<Vec<u8>>,
        #[prost(int32, optional, tag = "2")]
        pub length: Option<i32>,
        #[prost(message, optional, tag = "3")]
        pub attributes: Option<ListAttributes>,
        #[prost(message, optional, tag = "5")]
        pub contents: Option<ListItems>,
        #[prost(bytes = "vec", repeated, tag = "8")]
        pub resulting_revisions: Vec<Vec<u8>>,
        #[prost(string, optional, tag = "16")]
        pub owner_username: Option<String>,
    }
}

pub mod connect {
    use prost::Message;
    use std::collections::HashMap;

    pub const MEMBER_CONNECT_STATE: i32 = 2;

    pub const REASON_NEW_DEVICE: i32 = 3;
    pub const REASON_PLAYER_STATE_CHANGED: i32 = 4;
    pub const REASON_VOLUME_CHANGED: i32 = 5;
    pub const REASON_BECAME_INACTIVE: i32 = 7;

    pub const DEVICE_COMPUTER: i32 = 1;
    pub const DEVICE_TABLET: i32 = 2;
    pub const DEVICE_SMARTPHONE: i32 = 3;
    pub const DEVICE_SPEAKER: i32 = 4;
    pub const DEVICE_TV: i32 = 5;
    pub const DEVICE_AVR: i32 = 6;
    pub const DEVICE_STB: i32 = 7;
    pub const DEVICE_AUDIO_DONGLE: i32 = 8;
    pub const DEVICE_GAME_CONSOLE: i32 = 9;
    pub const DEVICE_CAST_VIDEO: i32 = 10;
    pub const DEVICE_CAST_AUDIO: i32 = 11;
    pub const DEVICE_AUTOMOBILE: i32 = 12;
    pub const DEVICE_SMARTWATCH: i32 = 13;
    pub const DEVICE_CHROMEBOOK: i32 = 14;
    pub const DEVICE_CAR_THING: i32 = 101;
    pub const DEVICE_OBSERVER: i32 = 102;
    pub const AUDIO_QUALITY_VERY_HIGH: i32 = 4;

    #[derive(Clone, PartialEq, Message)]
    pub struct ClusterUpdate {
        #[prost(message, optional, tag = "1")]
        pub cluster: Option<Cluster>,
        #[prost(int32, tag = "2")]
        pub update_reason: i32,
        #[prost(string, tag = "3")]
        pub ack_id: String,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Cluster {
        #[prost(int64, tag = "1")]
        pub changed_timestamp_ms: i64,
        #[prost(string, tag = "2")]
        pub active_device_id: String,
        #[prost(message, optional, tag = "3")]
        pub player_state: Option<PlayerState>,
        #[prost(map = "string, message", tag = "4")]
        pub device: HashMap<String, DeviceInfo>,
        #[prost(int64, tag = "9")]
        pub server_timestamp_ms: i64,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct PutStateRequest {
        #[prost(string, tag = "1")]
        pub callback_url: String,
        #[prost(message, optional, tag = "2")]
        pub device: Option<Device>,
        #[prost(int32, tag = "3")]
        pub member_type: i32,
        #[prost(bool, tag = "4")]
        pub is_active: bool,
        #[prost(int32, tag = "5")]
        pub put_state_reason: i32,
        #[prost(uint32, tag = "6")]
        pub message_id: u32,
        #[prost(string, tag = "7")]
        pub last_command_sent_by_device_id: String,
        #[prost(uint32, tag = "8")]
        pub last_command_message_id: u32,
        #[prost(uint64, tag = "9")]
        pub started_playing_at: u64,
        #[prost(uint64, tag = "11")]
        pub has_been_playing_for_ms: u64,
        #[prost(uint64, tag = "12")]
        pub client_side_timestamp: u64,
        #[prost(bool, tag = "13")]
        pub only_write_player_state: bool,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Device {
        #[prost(message, optional, tag = "1")]
        pub device_info: Option<DeviceInfo>,
        #[prost(message, optional, tag = "2")]
        pub player_state: Option<PlayerState>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct DeviceAlias {
        #[prost(uint32, tag = "1")]
        pub id: u32,
        #[prost(string, tag = "2")]
        pub display_name: String,
        #[prost(bool, tag = "3")]
        pub is_group: bool,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct DeviceInfo {
        #[prost(bool, tag = "1")]
        pub can_play: bool,
        #[prost(uint32, tag = "2")]
        pub volume: u32,
        #[prost(string, tag = "3")]
        pub name: String,
        #[prost(message, optional, tag = "4")]
        pub capabilities: Option<Capabilities>,
        #[prost(string, tag = "6")]
        pub device_software_version: String,
        #[prost(int32, tag = "7")]
        pub device_type: i32,
        #[prost(string, tag = "9")]
        pub spirc_version: String,
        #[prost(string, tag = "10")]
        pub device_id: String,
        #[prost(string, tag = "13")]
        pub client_id: String,
        #[prost(string, tag = "14")]
        pub brand: String,
        #[prost(string, tag = "15")]
        pub model: String,
        #[prost(uint32, tag = "19")]
        pub selected_alias_id: u32,
        #[prost(map = "uint32, message", tag = "20")]
        pub device_aliases: HashMap<u32, DeviceAlias>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Capabilities {
        #[prost(bool, tag = "2")]
        pub can_be_player: bool,
        #[prost(bool, tag = "5")]
        pub gaia_eq_connect_id: bool,
        #[prost(bool, tag = "7")]
        pub is_observable: bool,
        #[prost(int32, tag = "8")]
        pub volume_steps: i32,
        #[prost(string, repeated, tag = "9")]
        pub supported_types: Vec<String>,
        #[prost(bool, tag = "10")]
        pub command_acks: bool,
        #[prost(bool, tag = "12")]
        pub hidden: bool,
        #[prost(bool, tag = "13")]
        pub disable_volume: bool,
        #[prost(bool, tag = "15")]
        pub supports_playlist_v2: bool,
        #[prost(bool, tag = "16")]
        pub is_controllable: bool,
        #[prost(bool, tag = "19")]
        pub supports_transfer_command: bool,
        #[prost(bool, tag = "20")]
        pub supports_command_request: bool,
        #[prost(bool, tag = "22")]
        pub needs_full_player_state: bool,
        #[prost(bool, tag = "23")]
        pub supports_gzip_pushes: bool,
        #[prost(bool, tag = "25")]
        pub supports_set_options_command: bool,
        #[prost(int32, tag = "30")]
        pub supported_audio_quality: i32,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct SetVolumeCommand {
        #[prost(int32, tag = "1")]
        pub volume: i32,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ContextIndex {
        #[prost(uint32, tag = "1")]
        pub page: u32,
        #[prost(uint32, tag = "2")]
        pub track: u32,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct PlayOrigin {
        #[prost(string, tag = "1")]
        pub feature_identifier: String,
        #[prost(string, tag = "2")]
        pub feature_version: String,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ContextPlayerOptions {
        #[prost(bool, tag = "1")]
        pub shuffling_context: bool,
        #[prost(bool, tag = "2")]
        pub repeating_context: bool,
        #[prost(bool, tag = "3")]
        pub repeating_track: bool,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ProvidedTrack {
        #[prost(string, tag = "1")]
        pub uri: String,
        #[prost(string, tag = "2")]
        pub uid: String,
        #[prost(map = "string, string", tag = "3")]
        pub metadata: HashMap<String, String>,
        #[prost(string, tag = "6")]
        pub provider: String,
        #[prost(string, tag = "8")]
        pub album_uri: String,
        #[prost(string, tag = "10")]
        pub artist_uri: String,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct PlayerState {
        #[prost(int64, tag = "1")]
        pub timestamp: i64,
        #[prost(string, tag = "2")]
        pub context_uri: String,
        #[prost(string, tag = "3")]
        pub context_url: String,
        #[prost(message, optional, tag = "5")]
        pub play_origin: Option<PlayOrigin>,
        #[prost(message, optional, tag = "6")]
        pub index: Option<ContextIndex>,
        #[prost(message, optional, tag = "7")]
        pub track: Option<ProvidedTrack>,
        #[prost(string, tag = "8")]
        pub playback_id: String,
        #[prost(double, tag = "9")]
        pub playback_speed: f64,
        #[prost(int64, tag = "10")]
        pub position_as_of_timestamp: i64,
        #[prost(int64, tag = "11")]
        pub duration: i64,
        #[prost(bool, tag = "12")]
        pub is_playing: bool,
        #[prost(bool, tag = "13")]
        pub is_paused: bool,
        #[prost(bool, tag = "14")]
        pub is_buffering: bool,
        #[prost(bool, tag = "15")]
        pub is_system_initiated: bool,
        #[prost(message, optional, tag = "16")]
        pub options: Option<ContextPlayerOptions>,
        #[prost(message, repeated, tag = "19")]
        pub prev_tracks: Vec<ProvidedTrack>,
        #[prost(message, repeated, tag = "20")]
        pub next_tracks: Vec<ProvidedTrack>,
        #[prost(map = "string, string", tag = "21")]
        pub context_metadata: HashMap<String, String>,
        #[prost(string, tag = "23")]
        pub session_id: String,
        #[prost(string, tag = "24")]
        pub queue_revision: String,
        #[prost(int64, tag = "25")]
        pub position: i64,
    }
}

pub mod transfer {
    use prost::Message;
    use std::collections::HashMap;

    #[derive(Clone, PartialEq, Message)]
    pub struct ContextTrack {
        #[prost(string, optional, tag = "1")]
        pub uri: Option<String>,
        #[prost(string, optional, tag = "2")]
        pub uid: Option<String>,
        #[prost(bytes = "vec", optional, tag = "3")]
        pub gid: Option<Vec<u8>>,
        #[prost(map = "string, string", tag = "4")]
        pub metadata: HashMap<String, String>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct ContextPage {
        #[prost(string, optional, tag = "1")]
        pub page_url: Option<String>,
        #[prost(string, optional, tag = "2")]
        pub next_page_url: Option<String>,
        #[prost(message, repeated, tag = "4")]
        pub tracks: Vec<ContextTrack>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Context {
        #[prost(string, optional, tag = "1")]
        pub uri: Option<String>,
        #[prost(string, optional, tag = "2")]
        pub url: Option<String>,
        #[prost(map = "string, string", tag = "3")]
        pub metadata: HashMap<String, String>,
        #[prost(message, repeated, tag = "5")]
        pub pages: Vec<ContextPage>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct TransferOptions {
        #[prost(bool, optional, tag = "1")]
        pub shuffling_context: Option<bool>,
        #[prost(bool, optional, tag = "2")]
        pub repeating_context: Option<bool>,
        #[prost(bool, optional, tag = "3")]
        pub repeating_track: Option<bool>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Playback {
        #[prost(int64, optional, tag = "1")]
        pub timestamp: Option<i64>,
        #[prost(int32, optional, tag = "2")]
        pub position_as_of_timestamp: Option<i32>,
        #[prost(double, optional, tag = "3")]
        pub playback_speed: Option<f64>,
        #[prost(bool, optional, tag = "4")]
        pub is_paused: Option<bool>,
        #[prost(message, optional, tag = "5")]
        pub current_track: Option<ContextTrack>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Session {
        #[prost(message, optional, tag = "2")]
        pub context: Option<Context>,
        #[prost(string, optional, tag = "3")]
        pub current_uid: Option<String>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct Queue {
        #[prost(message, repeated, tag = "1")]
        pub tracks: Vec<ContextTrack>,
        #[prost(bool, optional, tag = "2")]
        pub is_playing_queue: Option<bool>,
    }

    #[derive(Clone, PartialEq, Message)]
    pub struct TransferState {
        #[prost(message, optional, tag = "1")]
        pub options: Option<TransferOptions>,
        #[prost(message, optional, tag = "2")]
        pub playback: Option<Playback>,
        #[prost(message, optional, tag = "3")]
        pub current_session: Option<Session>,
        #[prost(message, optional, tag = "4")]
        pub queue: Option<Queue>,
    }
}

pub mod storage {
    use prost::Message;

    pub const RESULT_CDN: i32 = 0;
    pub const RESULT_STORAGE: i32 = 1;
    pub const RESULT_RESTRICTED: i32 = 3;

    #[derive(Clone, PartialEq, Message)]
    pub struct StorageResolveResponse {
        #[prost(int32, tag = "1")]
        pub result: i32,
        #[prost(string, repeated, tag = "2")]
        pub cdnurl: Vec<String>,
        #[prost(bytes = "vec", tag = "4")]
        pub fileid: Vec<u8>,
    }
}
