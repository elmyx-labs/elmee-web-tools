//! Composition root for `web_search` and `web_fetch`.
//! This is the only crate that knows which plugins exist and wires them into `elmee-web-tools-core`.

use elmee_web_tools_core::fetch::FetchEngine;
use elmee_web_tools_core::search::SearchRouter;
use elmee_web_tools_core::traits::{HtmlConverter, SearchProvider};
use elmee_web_tools_fetch_adapters::{PdftotextExtractor, default_adapters};
use elmee_web_tools_fetch_html::DefaultHtmlConverter;
use elmee_web_tools_search_apis::KeyedApisProvider;
use elmee_web_tools_search_public::PublicApisProvider;
use elmee_web_tools_search_searxng::SearxngProvider;
use std::sync::Arc;

pub fn build_fetch_engine() -> Arc<FetchEngine> {
    let html: Arc<dyn HtmlConverter> = Arc::new(DefaultHtmlConverter);
    let adapters = default_adapters(Arc::clone(&html));
    Arc::new(FetchEngine::new(
        html,
        adapters,
        Some(Arc::new(PdftotextExtractor)),
    ))
}

pub fn build_search_router() -> Arc<SearchRouter> {
    let providers: Vec<Arc<dyn SearchProvider>> = vec![
        Arc::new(PublicApisProvider),
        Arc::new(SearxngProvider),
        Arc::new(KeyedApisProvider),
    ];
    Arc::new(SearchRouter::new(providers, build_fetch_engine()))
}
