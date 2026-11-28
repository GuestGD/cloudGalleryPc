use crate::providers::{
    CloudProvider, ConnectionInfo, ProviderCapabilities, ProviderError, ProviderResult, RemoteDocItem,
};
use async_trait::async_trait;
use futures_util::stream::StreamExt;
use regex::Regex;
use serde_json::Value;
use std::time::Duration;
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;

use reqwest::header::{HeaderValue, RANGE};

const API_URL: &str = "https://api.vk.com/method/";
const API_VERSION: &str = "5.131";
const REQUEST_TIMEOUT_SECS: u64 = 30;
const EXECUTE_BATCH_PAUSE_MS: u64 = 250;
const REFRESH_BATCH_SIZE: usize = 100;

static TAG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

fn tags_regex() -> &'static Regex {
    TAG_RE.get_or_init(|| Regex::new(r"#[A-Za-zА-Яа-яЁё0-9_]+").unwrap())
}

pub struct VkProvider {
    client: reqwest::Client,
}

impl VkProvider {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .user_agent(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36",
            )
            .cookie_store(true)
            .redirect(reqwest::redirect::Policy::limited(10))
            .connect_timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
            .read_timeout(Duration::from_secs(120))
            .build()
            .expect("не удалось создать reqwest client");
        Self { client }
    }

    async fn api_call(
        &self,
        method: &str,
        params: &[(&str, String)],
        access_token: &str,
    ) -> ProviderResult<Value> {
        let mut req_params = params.to_vec();
        req_params.push(("access_token".into(), access_token.to_string()));
        req_params.push(("v".into(), API_VERSION.to_string()));

        let url = format!("{}{}", API_URL, method);
        let mut backoff_ms: u64 = 500;
        for attempt in 1..=3 {
            let resp = self
                .client
                .post(&url)
                .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
                .form(&req_params)
                .send()
                .await;

            let resp = match resp {
                Ok(r) => r,
                // Сетевые ошибки (DNS, таймаут, сброс сокета) — повторяем запрос с бэкоффом и джиттером.
                Err(e) if attempt < 3 => {
                    let sleep_ms = 1000 * attempt as u64 + network_jitter_ms();
                    eprintln!(
                        "[VK Network Retry] Попытка {}/3 для {}: {}. Пауза {} мс...",
                        attempt, method, e, sleep_ms
                    );
                    tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
                    continue;
                }
                Err(e) => return Err(ProviderError::Network(e.to_string())),
            };

            let status = resp.status();
            let body: Value = match resp.json().await {
                Ok(b) => b,
                Err(e) => return Err(ProviderError::Network(e.to_string())),
            };

            if status.is_success() {
                if let Some(err) = body.get("error") {
                    let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
                    let msg = err
                        .get("error_msg")
                        .and_then(|m| m.as_str())
                        .unwrap_or("unknown")
                        .to_string();

                    if code == 9 {
                        let wait_ms = err
                            .get("wait")
                            .and_then(|w| w.as_u64())
                            .unwrap_or(backoff_ms);
                        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                        backoff_ms = (backoff_ms * 2).min(10000);
                        continue;
                    }
                    if code == 6 {
                        tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                        backoff_ms = (backoff_ms * 2).min(10000);
                        continue;
                    }
                    return Err(ProviderError::Fatal(format!("VK API error {}: {}", code, msg)));
                }
                return Ok(body);
            } else {
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                backoff_ms = (backoff_ms * 2).min(10000);
                continue;
            }
        }
        Err(ProviderError::Fatal("VK API failed after retries".into()))
    }

    pub fn normalize_url(url: &str) -> String {
        if url.starts_with("http://") {
            return format!("https://{}", &url["http://".len()..]);
        }
        url.to_string()
    }

    pub fn normalize_vk_url(url: &str) -> String {
        if url.is_empty() {
            return String::new();
        }
        if url.starts_with("http://") {
            return format!("https://{}", &url["http://".len()..]);
        }
        url.to_string()
    }

    pub fn parse_tags(text: &str) -> Vec<String> {
        tags_regex()
            .find_iter(text)
            .map(|m| m.as_str().to_string())
            .collect()
    }
}

impl VkProvider {
    async fn execute_with_fallback(
        &self,
        token: &str,
        peer_id: &str,
        code: &str,
        offset: i64,
    ) -> ProviderResult<Value> {
        let result = self
            .api_call(
                "execute",
                &[
                    ("code".into(), code.to_string()),
                    ("peer_id".into(), peer_id.to_string()),
                    ("offset".into(), offset.to_string()),
                ],
                token,
            )
            .await;

        if result.is_err() {
            return self
                .api_call(
                    "messages.getHistory",
                    &[
                        ("peer_id".into(), peer_id.to_string()),
                        ("count".into(), "200".to_string()),
                        ("offset".into(), offset.to_string()),
                    ],
                    token,
                )
                .await
                .map(|v| {
                    let items = v.get("response").and_then(|r| r.get("items")).cloned().unwrap_or(Value::Null);
                    serde_json::json!({"items": items})
                });
        }
        result
    }

    fn extract_docs_from_message(&self, msg: &Value, peer_id: &str) -> Option<RemoteDocItem> {
        let msg_id = msg.get("id")?.as_i64()?;
        let date = msg.get("date").and_then(|d| d.as_i64()).unwrap_or(0);
        let text = msg.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string();
        let tags = VkProvider::parse_tags(&text);

        let attachments = msg.get("attachments")?.as_array()?;
        for att in attachments {
            if att.get("type")?.as_str()? != "doc" {
                continue;
            }
            let doc = att.get("doc")?;
            let owner_id = doc.get("owner_id").and_then(|v| v.as_i64()).unwrap_or(0);
            let doc_id = doc.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let title = doc
                .get("title")
                .and_then(|t| t.as_str())
                .unwrap_or("без названия")
                .to_string();
            let size = doc.get("size").and_then(|v| v.as_i64()).unwrap_or(0);
            let ext = doc
                .get("ext")
                .and_then(|e| e.as_str())
                .unwrap_or("bin")
                .to_string();
            let raw_url = doc.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let url = Self::normalize_vk_url(raw_url);

            return Some(RemoteDocItem {
                doc_key: format!("vk_default:doc{}_{}", owner_id, doc_id),
                owner_id,
                doc_id,
                title,
                size,
                ext,
                date,
                text,
                tags,
                msg_id,
                url,
                provider_meta: serde_json::json!({"peer_id": peer_id, "owner_id": owner_id, "doc_id": doc_id}),
            });
        }
        None
    }
}

#[async_trait]
impl CloudProvider for VkProvider {
    fn name(&self) -> &str {
        "vk"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_streaming: true,
            max_concurrent_downloads: 2,
        }
    }

    async fn test_connection(&self, token: &str, group_id: &str, peer_id: &str) -> ProviderResult<ConnectionInfo> {
        let groups_resp = self.api_call(
            "groups.getById",
            &[("group_ids".into(), group_id.to_string())],
            token,
        ).await?;
        let groups = groups_resp
            .get("response")
            .and_then(|r| r.as_array())
            .ok_or_else(|| ProviderError::Fatal("groups.getById: no response array".into()))?;
        if groups.is_empty() {
            return Err(ProviderError::Fatal(format!("группа не найдена: {}", group_id)));
        }
        let group = &groups[0];
        let group_name = group
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("неизвестно")
            .to_string();
        let is_closed = group.get("is_closed").and_then(|c| c.as_i64()).unwrap_or(0) != 0;

        let peer_id_num: i64 = peer_id.parse().unwrap_or(0);
        let peer_label = if peer_id_num < 2_000_000_000 {
            // Личная страница — запрашиваем имя через users.get
            let users_resp = self.api_call(
                "users.get",
                &[
                    ("user_ids".into(), peer_id.to_string()),
                    ("fields".into(), "screen_name".to_string()),
                ],
                token,
            ).await?;
            let users = users_resp
                .get("response")
                .and_then(|r| r.as_array())
                .and_then(|arr| arr.first())
                .ok_or_else(|| ProviderError::Fatal("users.get: no response array".into()))?;
            let first_name = users.get("first_name").and_then(|v| v.as_str()).unwrap_or("");
            let last_name = users.get("last_name").and_then(|v| v.as_str()).unwrap_or("");
            let name = format!("{} {}", first_name, last_name).trim().to_string();
            if name.is_empty() {
                users.get("screen_name").and_then(|v| v.as_str()).unwrap_or(peer_id).to_string()
            } else {
                name
            }
        } else {
            // Беседа или сообщество — через messages.getConversationsById
            let conv_resp = self
                .api_call(
                    "messages.getConversationsById",
                    &[("peer_ids".into(), peer_id.to_string())],
                    token,
                )
                .await?;
            let conversations = conv_resp
                .get("response")
                .and_then(|r| r.get("items"))
                .and_then(|i| i.as_array())
                .ok_or_else(|| ProviderError::Fatal("messages.getConversationsById: no items".into()))?;
            if let Some(conv) = conversations.first() {
                let peer = conv.get("peer").and_then(|p| p.as_object()).cloned().unwrap_or_default();
                let peer_type = peer.get("type").and_then(|t| t.as_str()).unwrap_or("");
                if peer_type == "chat" {
                    conv.get("chat_settings")
                        .and_then(|c| c.get("title"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("беседа")
                        .to_string()
                } else {
                    let first_name = peer.get("first_name").and_then(|v| v.as_str()).unwrap_or("");
                    let last_name = peer.get("last_name").and_then(|v| v.as_str()).unwrap_or("");
                    let name = format!("{} {}", first_name, last_name).trim().to_string();
                    if name.is_empty() {
                        group.get("name").and_then(|n| n.as_str()).unwrap_or("получатель").to_string()
                    } else {
                        name
                    }
                }
            } else {
                peer_id.to_string()
            }
        };

        Ok(ConnectionInfo {
            group_name,
            is_closed,
            peer_label,
        })
    }

    async fn sync_incremental(&self, token: &str, peer_id: &str, since_msg_id: i64) -> ProviderResult<Vec<RemoteDocItem>> {
        let mut items: Vec<RemoteDocItem> = Vec::new();

        if since_msg_id == 0 {
            eprintln!(
                "[Sync] Full history sync: since=0, peer_id={}, starting from offset 0",
                peer_id
            );
            let mut offset: i64 = 0;
            let mut total_fetched: usize = 0;
            let mut total_docs: usize = 0;
            loop {
                let code = r#"
                    var items = [];
                    var offset = $offset;
                    var count = 10;
                    while (count > 0) {
                        var batch = API.messages.getHistory({"peer_id": $peer_id, "count": 200, "offset": offset, "extended": 0});
                        items = items.concat(batch.items);
                        offset = offset + batch.items.length;
                        if (batch.items.length < 200) { count = 0; }
                        count = count - 1;
                    }
                    return { items: items, offset: offset };
                "#;
                let result = self.execute_with_fallback(token, peer_id, code, offset).await?;
                let batch_items = result
                    .get("items")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                if batch_items.is_empty() {
                    eprintln!(
                        "[Sync] Full history sync: no more items at offset {}, done",
                        offset
                    );
                    break;
                }
                let batch_len = batch_items.len();
                total_fetched += batch_len;
                for msg_val in batch_items {
                    if let Some(item) = self.extract_docs_from_message(&msg_val, peer_id) {
                        total_docs += 1;
                        items.push(item);
                    }
                }
                eprintln!(
                    "[Sync] Fetched batch: {} messages, found {} doc attachments so far",
                    batch_len, total_docs
                );
                if batch_len < 200 {
                    break;
                }
                offset += batch_len as i64;
                tokio::time::sleep(Duration::from_millis(EXECUTE_BATCH_PAUSE_MS)).await;
            }
            eprintln!(
                "[Sync] Full history sync complete: {} total messages, {} doc attachments",
                total_fetched, total_docs
            );
        } else {
            eprintln!(
                "[Sync] Incremental sync: since={}, peer_id={}",
                since_msg_id, peer_id
            );
            let mut offset: i64 = 0;
            let mut total_fetched: usize = 0;
            let mut total_docs: usize = 0;
            loop {
                let resp = self
                    .api_call(
                        "messages.getHistory",
                        &[
                            ("peer_id".into(), peer_id.to_string()),
                            ("count".into(), "200".to_string()),
                            ("offset".into(), offset.to_string()),
                        ],
                        token,
                    )
                    .await?;

                let items_arr = resp
                    .get("response")
                    .and_then(|r| r.get("items"))
                    .and_then(|i| i.as_array())
                    .cloned()
                    .unwrap_or_default();

                if items_arr.is_empty() {
                    eprintln!(
                        "[Sync] Incremental sync: no more items at offset {}, done",
                        offset
                    );
                    break;
                }

                let arr_len = items_arr.len();
                total_fetched += arr_len;
                let mut stop = false;
                for msg_val in items_arr {
                    let msg_id = msg_val.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                    if msg_id <= since_msg_id {
                        eprintln!(
                            "[Sync] Incremental sync: reached cursor msg_id={} <= since={}, stopping",
                            msg_id, since_msg_id
                        );
                        stop = true;
                        break;
                    }
                    if let Some(item) = self.extract_docs_from_message(&msg_val, peer_id) {
                        total_docs += 1;
                        items.push(item);
                    }
                }

                eprintln!(
                    "[Sync] Fetched batch: {} messages, found {} doc attachments so far",
                    arr_len, total_docs
                );
                if stop || arr_len < 200 {
                    break;
                }
                offset += arr_len as i64;
                tokio::time::sleep(Duration::from_millis(EXECUTE_BATCH_PAUSE_MS)).await;
            }
            eprintln!(
                "[Sync] Incremental sync complete: {} total messages, {} doc attachments",
                total_fetched, total_docs
            );
        }

        Ok(items)
    }


    async fn refresh_urls(&self, token: &str, peer_id: &str, msg_ids: &[i64]) -> ProviderResult<Vec<(i64, String)>> {
        if peer_id.trim().is_empty() {
            eprintln!("[VK Error] peer_id is empty in refresh_urls!");
            return Err(ProviderError::Fatal("peer_id is empty in refresh_urls".into()));
        }
        let mut out: Vec<(i64, String)> = Vec::new();
        for chunk in msg_ids.chunks(REFRESH_BATCH_SIZE) {
            let ids_joined = chunk.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
            // Для сообществ в ВК передаём и cmids, и message_ids, а также peer_id
            let resp = self
                .api_call(
                    "messages.getByConversationMessageId",
                    &[
                        ("conversation_message_ids".into(), ids_joined.clone()),
                        ("peer_id".into(), peer_id.to_string()),
                    ],
                    token,
                )
                .await;

            let resp = match resp {
                Ok(r) => r,
                Err(_) => {
                    // Fallback на messages.getById с cmids
                    self.api_call(
                        "messages.getById",
                        &[
                            ("cmids".into(), ids_joined.clone()),
                            ("peer_id".into(), peer_id.to_string()),
                        ],
                        token,
                    )
                    .await?
                }
            };

            if let Some(items) = resp.get("items").and_then(|v| v.as_array()) {
                for msg in items {
                    let msg_id = msg.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                    let cmid = msg.get("conversation_message_id").and_then(|v| v.as_i64()).unwrap_or(0);
                    let effective_id = if msg_id > 0 { msg_id } else { cmid };
                    if let Some(attachments) = msg.get("attachments").and_then(|v| v.as_array()) {
                        for att in attachments {
                            if att.get("type").and_then(|v| v.as_str()) == Some("doc") {
                                if let Some(doc) = att.get("doc") {
                                    let raw_url = doc.get("url").and_then(|v| v.as_str()).unwrap_or("");
                                    let clean_url = Self::normalize_vk_url(raw_url);
                                    if !clean_url.is_empty() {
                                        out.push((effective_id, clean_url.clone()));
                                        if msg_id > 0 && cmid > 0 {
                                            out.push((cmid, clean_url));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(out)
    }


    async fn download_stream(
        &self,
        url: &str,
        dest_part_path: &str,
        on_progress: Option<Box<dyn Fn(u64, u64) + Send + Sync>>,
        mut cancel: Option<tokio::sync::watch::Receiver<bool>>,
        resume_from: Option<u64>,
    ) -> ProviderResult<u64> {
        let mut download_url = url.to_string();
        if download_url.contains("vk.com/doc") || download_url.contains("vk.ru/doc") {
            // Добавляем dl=1 только если параметра dl= ещё нет в URL,
            // чтобы не сломать существующий dl=<hash> или api=1.
            if !download_url.contains("dl=") {
                if download_url.contains('?') {
                    download_url.push_str("&dl=1");
                } else {
                    download_url.push_str("?dl=1");
                }
            }
        }

        let resume_offset = resume_from.unwrap_or(0);
        let mut range_requested = resume_offset > 0;
        let mut tried_direct_from_html = false;
        loop {
            // Проверка отмены перед каждой попыткой (включая повторную загрузку
            // по прямой ссылке, извлечённой из HTML).
            if let Some(ref rx) = cancel {
                if *rx.borrow() {
                    return Err(ProviderError::Cancelled);
                }
            }

            let mut request = self
                .client
                .get(&download_url)
                .header(reqwest::header::ACCEPT, "*/*");
            // Докачка: просим сервер отдать только хвост файла начиная с offset.
            if range_requested {
                let range_value = HeaderValue::from_str(&format!("bytes={}-", resume_offset))
                    .map_err(|e| ProviderError::Fatal(format!("invalid Range header: {}", e)))?;
                request = request.header(RANGE, range_value);
            }

            let resp = request
                .send()
                .await
                .map_err(|e| ProviderError::Network(e.to_string()))?;

            let status = resp.status();
            let final_url = resp.url().as_str().to_string();
            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_lowercase();

            // ВК может отдать HTML-страницу вместо файла (устаревшая ссылка,
            // требуются куки, или страница-обёртка с прямой ссылкой на файл).
            if content_type.contains("text/html") {
                if tried_direct_from_html {
                    return Err(ProviderError::UrlExpired);
                }
                let html = resp.text().await.unwrap_or_default();
                let title = extract_html_title(&html);
                let snippet: String = html
                    .lines()
                    .map(|l| l.trim())
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(400)
                    .collect();
                eprintln!(
                    "[VK] HTML вместо файла: status={}, final_url={}, title={:?}, html={:?}",
                    status, final_url, title, snippet
                );

                // Пробуем вытащить прямую CDN-ссылку из HTML и скачать по ней 1 раз.
                if let Some(direct_url) = extract_direct_cdn_url(&html) {
                    eprintln!(
                        "[VK] Прямая ссылка найдена в HTML, повторная загрузка: {}",
                        direct_url
                    );
                    download_url = direct_url;
                    tried_direct_from_html = true;
                    continue;
                }

                return Err(ProviderError::UrlExpired);
            }

            if range_requested && status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
                eprintln!(
                    "[VK] HTTP 416 для Range={} — сбрасываем Range и качаем с нуля",
                    resume_offset
                );
                range_requested = false;
                continue;
            }

            if !status.is_success() {
                return Err(ProviderError::Fatal(format!("HTTP {}", status)));
            }

            let total_size = resp.content_length().unwrap_or(0);
            let mut stream = resp.bytes_stream();

            // 206 Partial Content — сервер взял Range, дописываем в конец .part.
            // 200 OK — сервер проигнорировал Range, качаем заново с 0.
            let honoured_range = range_requested && status == 206;
            if range_requested && !honoured_range {
                eprintln!(
                    "[VK] Сервер не поддержал Range (status={}), перезаписываем файл с нуля",
                    status
                );
            }
            let mut downloaded: u64 = if honoured_range { resume_offset } else { 0 };
            let mut file = if honoured_range {
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(dest_part_path)
                    .await
                    .map_err(|e| {
                        ProviderError::Fatal(format!("cannot open part file for append: {}", e))
                    })?
            } else {
                File::create(dest_part_path)
                    .await
                    .map_err(|e| ProviderError::Fatal(format!("cannot create part file: {}", e)))?
            };

            let mut was_cancelled = false;
            loop {
                let chunk = if let Some(ref mut rx) = cancel {
                    if *rx.borrow() {
                        was_cancelled = true;
                        break;
                    }
                    match tokio::select! {
                        _ = rx.changed() => {
                            if *rx.borrow() {
                                was_cancelled = true;
                                break;
                            }
                            continue;
                        }
                        res = stream.next() => res,
                    } {
                        Some(res) => res,
                        None => break,
                    }
                } else {
                    match stream.next().await {
                        Some(res) => res,
                        None => break,
                    }
                };

                let chunk = chunk.map_err(|e| ProviderError::Network(e.to_string()))?;
                file.write_all(&chunk)
                    .await
                    .map_err(|e| ProviderError::Fatal(format!("write error: {}", e)))?;
                downloaded += chunk.len() as u64;
                if let Some(cb) = &on_progress {
                    // При докачке общий прогресс = offset + уже полученные чанки.
                    cb(downloaded, if honoured_range { 0 } else { total_size });
                }
            }

            if was_cancelled {
                let _ = file.flush().await;
                return Err(ProviderError::Cancelled);
            }
            file.flush().await.map_err(|e| ProviderError::Fatal(format!("flush error: {}", e)))?;
            return Ok(downloaded);
        }
    }
}

/// Случайная добавка 0..499 мс к паузе между повторами при сетевой ошибке,
/// чтобы повторные запросы не шли строго синхронно.
fn network_jitter_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() % 500)
        .unwrap_or(0) as u64
}

/// Извлечь содержимое тега <title> из HTML для диагностики.
fn extract_html_title(html: &str) -> Option<String> {
    let re = Regex::new(r"(?i)<title>(.*?)</title>").ok()?;
    re.captures(html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .filter(|s| !s.is_empty())
}

/// Вытащить прямую ссылку на файл из HTML-обёртки ВК
/// (ссылки на userapi.com / vk.com / vk.ru с параметром dl=).
fn extract_direct_cdn_url(html: &str) -> Option<String> {
    let re = Regex::new(
        r#"https?://[^"'\s<>]*?(?:userapi\.com|vk\.com|vk\.ru)[^"'\s<>]*"#,
    )
    .ok()?;
    for m in re.find_iter(html) {
        let mut url = m.as_str().replace("&amp;", "&");
        url = url.replace("&quot;", "\"").replace("&#39;", "'");
        if url.contains("dl=") || url.contains("userapi.com") {
            return Some(url);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_tags() {
        let tags = VkProvider::parse_tags("текст #тест1 #тест2 и ещё #тест1");
        assert_eq!(tags, vec!["#тест1", "#тест2", "#тест1"]);
    }

    #[test]
    fn test_parse_tags_empty() {
        let tags = VkProvider::parse_tags("без тегов");
        assert!(tags.is_empty());
    }

    #[test]
    fn test_normalize_url_http_to_https() {
        assert_eq!(
            VkProvider::normalize_url("http://example.com/file.doc"),
            "https://example.com/file.doc"
        );
    }

    #[test]
    fn test_normalize_url_already_https() {
        assert_eq!(
            VkProvider::normalize_url("https://example.com/file.doc"),
            "https://example.com/file.doc"
        );
    }

    #[test]
    fn test_extract_docs_from_message() {
        let provider = VkProvider::new();
        let msg = serde_json::json!({
            "id": 123,
            "date": 1700000000,
            "text": "документ #doc",
            "attachments": [
                {
                    "type": "doc",
                    "doc": {
                        "owner_id": 1,
                        "id": 2,
                        "title": "файл",
                        "size": 100,
                        "ext": "doc",
                        "url": "http://example.com/f.doc"
                    }
                }
            ]
        });
        let item = provider.extract_docs_from_message(&msg, "peer1").unwrap();
        assert_eq!(item.doc_key, "vk_default:doc1_2");
        assert_eq!(item.msg_id, 123);
        assert_eq!(item.tags, vec!["#doc"]);
        assert_eq!(item.size, 100);
        assert_eq!(item.url, "https://example.com/f.doc");
    }
}


