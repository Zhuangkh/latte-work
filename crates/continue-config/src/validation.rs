use anyhow::{Result, bail};
use continue_protocol::{Provider, ProviderAuth, ProviderProtocol};

pub fn validate_provider(provider: &Provider, credential: &str) -> Result<()> {
    if provider.id.is_empty()
        || provider.id.len() > 100
        || provider.name.is_empty()
        || provider.name.chars().count() > 80
        || provider.name.chars().any(char::is_control)
    {
        bail!("Provider 名称或 ID 无效（名称最多 80 个字符）");
    }
    if provider.base_url.len() > 2048 {
        bail!("Provider 地址过长");
    }
    let url = url::Url::parse(&provider.base_url)
        .map_err(|_| anyhow::anyhow!("请填写有效的 Provider Base URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("Base URL 必须是 HTTP(S) 地址，不能包含用户名、密码、查询参数或片段");
    }
    if provider.models.len() > 256 {
        bail!("每个 Provider 最多配置 256 个模型");
    }
    for model in std::iter::once(&provider.model).chain(provider.models.iter()) {
        if model.is_empty()
            || model.len() > 256
            || model.starts_with('-')
            || model.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            bail!("请填写有效的模型 ID（不能包含空白，最多 256 字节）");
        }
    }
    if provider.model_labels.len() > 257
        || provider.model_labels.iter().any(|(id, name)| {
            id.is_empty()
                || id.len() > 256
                || id.chars().any(|c| c.is_whitespace() || c.is_control())
                || name.chars().count() > 80
                || name.chars().any(char::is_control)
        })
    {
        bail!("模型显示名称最多 80 个字符，映射数量最多 257 个");
    }
    let mut seen = std::collections::HashSet::new();
    if provider.models_1m.len() > 257
        || (!provider.models_1m.is_empty()
            && provider.protocol != ProviderProtocol::AnthropicMessages)
        || provider.models_1m.iter().any(|model| {
            model.len() > 252
                || model.to_ascii_lowercase().ends_with("[1m]")
                || (model != &provider.model && !provider.models.contains(model))
                || !seen.insert(model)
        })
    {
        bail!("1M 支持须关联 Anthropic 接口中已有的模型，且模型 ID 加后缀后不超过 256 字节");
    }
    if provider.auth == ProviderAuth::None {
        if !credential.is_empty() {
            bail!("无需认证的 Provider 不应保存凭据");
        }
        return Ok(());
    }
    if credential.trim().is_empty()
        || credential.len() > 8192
        || credential.chars().any(char::is_control)
    {
        bail!("凭据不能为空、超过 8192 字节或包含控制字符");
    }
    Ok(())
}
