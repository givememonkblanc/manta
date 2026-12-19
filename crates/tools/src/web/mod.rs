mod fetch;
mod html;
mod search;

pub use fetch::WebFetchTool;
pub use html::html_to_clean_text;
pub use search::{WebSearchTool, parse_ddg_html_results, parse_ddg_lite_results};
