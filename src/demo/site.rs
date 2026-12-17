//! Tea shop (`examples/site`) SSR data & routing parity with `phpeir/examples/site`.
//!
//! Catalog matches `phpeir/examples/site/ui/Catalog.lyn`:
//! - `green-tea` — Green tea ($4.50) — Sencha from Shizuoka.
//! - `black-tea` — Black tea ($3.90) — Assam, strong and malty.
//! - `mug` — Mug ($12.00) — Stoneware, 350 ml.
//! - `teapot` — Teapot ($34.00) — Cast iron, 0.8 l.

use std::collections::BTreeMap;

use crate::demo::{PageSsrData, PageSsrDecision};
use crate::http::{Request, Response};
use crate::json::Json;

pub struct CatalogItem {
    pub sku: &'static str,
    pub name: &'static str,
    pub price_cents: i64,
    pub about: &'static str,
}

pub const CATALOG: &[CatalogItem] = &[
    CatalogItem {
        sku: "green-tea",
        name: "Green tea",
        price_cents: 450,
        about: "Sencha from Shizuoka.",
    },
    CatalogItem {
        sku: "black-tea",
        name: "Black tea",
        price_cents: 390,
        about: "Assam, strong and malty.",
    },
    CatalogItem {
        sku: "mug",
        name: "Mug",
        price_cents: 1200,
        about: "Stoneware, 350 ml.",
    },
    CatalogItem {
        sku: "teapot",
        name: "Teapot",
        price_cents: 3400,
        about: "Cast iron, 0.8 l.",
    },
];

pub fn prepare_page(route_path: &str, req: &Request) -> PageSsrDecision {
    let mut data = PageSsrData::default();
    data.extra_head = "<link rel=\"stylesheet\" href=\"/site.css\">\n".to_string();

    match route_path {
        "/" => {
            data.title = "Tea shop".to_string();
            PageSsrDecision::Render(data)
        }
        "/about" => {
            data.title = "About us".to_string();
            data.extra_head
                .push_str("<meta name=\"description\" content=\"Who sells the tea\">\n");
            PageSsrDecision::Render(data)
        }
        "/products" => {
            let sort = req.query.get("sort").map(String::as_str).unwrap_or("name");
            let q = req.query.get("q").map(String::as_str).unwrap_or("");
            let q_lower = q.to_lowercase();

            let mut filtered: Vec<&CatalogItem> = CATALOG
                .iter()
                .filter(|item| q_lower.is_empty() || item.name.to_lowercase().contains(&q_lower))
                .collect();
            if sort == "price" {
                filtered.sort_by_key(|a| a.price_cents);
            } else {
                filtered.sort_by(|a, b| a.name.cmp(b.name));
            }

            let items_json: Vec<Json> = filtered
                .into_iter()
                .map(|p| {
                    Json::from_pairs([
                        ("sku", Json::from(p.sku)),
                        ("name", Json::from(p.name)),
                        ("price", Json::Int(p.price_cents)),
                        ("about", Json::from(p.about)),
                    ])
                })
                .collect();

            data.title = if q.is_empty() {
                "Products".to_string()
            } else {
                format!("Products matching {}", q)
            };
            data.page_props.insert("sort".into(), Json::from(sort));
            data.page_props.insert("q".into(), Json::from(q));
            data.page_state.insert("items".into(), Json::Array(items_json));
            data.page_state.insert("q".into(), Json::from(q));
            data.page_state.insert("sort".into(), Json::from(sort));
            PageSsrDecision::Render(data)
        }
        "/products/{sku}" => {
            let sku = req.params.get("sku").map(String::as_str).unwrap_or("");
            if sku == "tea" {
                return PageSsrDecision::Response(
                    Response::redirect("/products/green-tea", 302).unwrap_or_else(|_| Response::text(302, "")),
                );
            }
            let Some(prod) = CATALOG.iter().find(|p| p.sku == sku) else {
                return PageSsrDecision::NotFound;
            };
            data.title = prod.name.to_string();
            let prod_json = Json::from_pairs([
                ("sku", Json::from(prod.sku)),
                ("name", Json::from(prod.name)),
                ("price", Json::Int(prod.price_cents)),
                ("about", Json::from(prod.about)),
            ]);
            data.page_props.insert("sku".into(), Json::from(prod.sku));
            data.page_props.insert("product".into(), prod_json.clone());
            data.page_state.insert("product".into(), prod_json);
            PageSsrDecision::Render(data)
        }
        _ => {
            data.title = "Not found".to_string();
            PageSsrDecision::Render(data)
        }
    }
}

pub fn catalog_json() -> Json {
    Json::Array(
        CATALOG
            .iter()
            .map(|p| {
                Json::from_pairs([
                    ("sku", Json::from(p.sku)),
                    ("name", Json::from(p.name)),
                    ("price", Json::Int(p.price_cents)),
                    ("about", Json::from(p.about)),
                ])
            })
            .collect(),
    )
}

#[allow(dead_code)]
pub fn default_layout_state() -> BTreeMap<String, Json> {
    let mut m = BTreeMap::new();
    m.insert("dark".into(), Json::Bool(false));
    m.insert("cart".into(), Json::object());
    m
}
