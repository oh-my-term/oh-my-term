use serde::{Deserialize, Serialize};

const DEFAULT_BASE_URL: &str = "https://open.feishu.cn";
const AUTHORIZE_URL: &str = "https://accounts.feishu.cn/open-apis/authen/v1/authorize";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuUser {
    pub open_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default)]
pub struct FeishuConfig {
    pub app_id: String,
    pub app_secret: String,
    pub redirect_uri: String,
    pub allowed_user: String,
    pub base_url: Option<String>,
}

impl FeishuConfig {
    fn base_url(&self) -> &str {
        self.base_url.as_deref().unwrap_or(DEFAULT_BASE_URL)
    }

    pub fn authorize_url(&self, state: &str) -> String {
        self.authorize_url_for(state, &self.redirect_uri)
    }

    pub(crate) fn authorize_url_for(&self, state: &str, redirect_uri: &str) -> String {
        format!(
            "{}?client_id={}&response_type=code&redirect_uri={}&scope=contact:user.base:readonly&state={}",
            AUTHORIZE_URL,
            urlencoding::encode(&self.app_id),
            urlencoding::encode(redirect_uri),
            urlencoding::encode(state),
        )
    }

    pub async fn exchange_code(&self, code: &str) -> Result<FeishuUser, String> {
        self.exchange_code_for(code, &self.redirect_uri).await
    }

    pub(crate) async fn exchange_code_for(
        &self,
        code: &str,
        redirect_uri: &str,
    ) -> Result<FeishuUser, String> {
        static CLIENT: std::sync::LazyLock<reqwest::Client> =
            std::sync::LazyLock::new(reqwest::Client::new);
        let token_url = format!("{}/open-apis/authen/v2/oauth/token", self.base_url());

        let body = serde_json::json!({
            "grant_type": "authorization_code",
            "client_id": self.app_id,
            "client_secret": self.app_secret,
            "code": code,
            "redirect_uri": redirect_uri,
        });

        let resp = CLIENT
            .post(&token_url)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("token exchange request: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body_text = resp.text().await.unwrap_or_default();
            return Err(format!(
                "token exchange: status {status}, body: {body_text}"
            ));
        }

        #[derive(Deserialize)]
        struct TokenResp {
            code: i64,
            msg: Option<String>,
            access_token: Option<String>,
        }

        let token_resp: TokenResp = resp
            .json()
            .await
            .map_err(|e| format!("decode token response: {e}"))?;

        if token_resp.code != 0 {
            return Err(format!(
                "token exchange error: {} (code {})",
                token_resp.msg.unwrap_or_default(),
                token_resp.code
            ));
        }

        let access_token = token_resp
            .access_token
            .ok_or("token exchange: empty access_token")?;

        // Step 2: Fetch user info
        let user_info_url = format!("{}/open-apis/authen/v1/user_info", self.base_url());

        let user_resp = CLIENT
            .get(&user_info_url)
            .header("Authorization", format!("Bearer {access_token}"))
            .send()
            .await
            .map_err(|e| format!("user info request: {e}"))?;

        if !user_resp.status().is_success() {
            return Err(format!(
                "user info: unexpected status {}",
                user_resp.status()
            ));
        }

        #[derive(Deserialize)]
        struct UserInfoResp {
            code: i64,
            msg: Option<String>,
            data: Option<FeishuUser>,
        }

        let user_info: UserInfoResp = user_resp
            .json()
            .await
            .map_err(|e| format!("decode user info response: {e}"))?;

        if user_info.code != 0 {
            return Err(format!(
                "user info error: {} (code {})",
                user_info.msg.unwrap_or_default(),
                user_info.code
            ));
        }

        user_info
            .data
            .ok_or_else(|| "user info: no data".to_string())
    }
}
