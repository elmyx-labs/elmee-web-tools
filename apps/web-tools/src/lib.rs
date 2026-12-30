//! Composition root for `web_search` and `web_fetch`.
//! This is the only crate that knows which plugins exist and wires them into `web-tools-core`.

use std::sync::Arc;
use web_tools_core::fetch::FetchEngine;
use web_tools_core::search::SearchRouter;
use web_tools_core::traits::{HtmlConverter, SearchProvider};
use web_tools_fetch_adapters::{PdftotextExtractor, default_adapters};
use web_tools_fetch_html::DefaultHtmlConverter;
use web_tools_search_apis::KeyedApisProvider;
use web_tools_search_public::PublicApisProvider;
use web_tools_search_searxng::SearxngProvider;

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
