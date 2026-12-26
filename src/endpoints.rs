use anyhow::{Context, Result};
use serde_json::Value;

use crate::settings::Request;

struct Endpoint {
    method: String,
    path: String,
}

/// Endpoints in the OpenAPI description that no request goes to, and how many there are in total.
pub fn unchecked(openapi: &str, requests: &[Request]) -> Result<(Vec<String>, usize)> {
    let openapi: Value = serde_json::from_str(openapi).context("the OpenAPI answer isn't JSON")?;
    let endpoints = endpoints(&openapi).context("the OpenAPI answer has no paths")?;
    let mut used = vec![false; endpoints.len()];
    for request in requests {
        let Some((method, path)) = request.send.split_once(' ') else {
            continue;
        };
        let path = path.split('?').next().unwrap_or_default();
        // `/users/me` fits `/users/{id}` too, so the endpoint with more fixed parts wins.
        let best = (0..endpoints.len())
            .filter(|index| endpoints[*index].method == method)
            .filter_map(|index| Some((fixed_parts(&endpoints[index].path, path)?, index)))
            .max();
        if let Some((_, index)) = best {
            used[index] = true;
        }
    }
    let unused = endpoints.iter().zip(used).filter(|(_, used)| !used);
    let names = unused
        .map(|(endpoint, _)| format!("{} {}", endpoint.method, endpoint.path))
        .collect();
    Ok((names, endpoints.len()))
}

fn endpoints(openapi: &Value) -> Option<Vec<Endpoint>> {
    const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];
    let prefix = prefix(openapi);
    let mut endpoints = Vec::new();
    for (path, operations) in openapi["paths"].as_object()? {
        for method in METHODS.iter().filter(|name| !operations[**name].is_null()) {
            endpoints.push(Endpoint {
                method: method.to_uppercase(),
                path: format!("{prefix}{path}"),
            });
        }
    }
    Some(endpoints)
}

/// The server url is either complete or just a path that all endpoints start with.
pub fn prefix(openapi: &Value) -> &str {
    let server = openapi["servers"][0]["url"].as_str().unwrap_or_default();
    let host_and_path = server.split_once("://").map_or(server, |(_, rest)| rest);
    match host_and_path.find('/') {
        Some(start) => host_and_path[start..].trim_end_matches('/'),
        None => "",
    }
}

/// How many parts of the path are fixed text, or `None` if the request doesn't fit it.
fn fixed_parts(endpoint: &str, request: &str) -> Option<usize> {
    let parts = |path: &str| -> Vec<String> {
        let path = path.trim_matches('/');
        path.split('/').map(String::from).collect()
    };
    let (endpoint, request) = (parts(endpoint), parts(request));
    if endpoint.len() != request.len() {
        return None;
    }
    let mut fixed = 0;
    for (expected, sent) in endpoint.iter().zip(&request) {
        if !expected.contains('{') {
            if expected != sent {
                return None;
            }
            fixed += 1;
        }
    }
    Some(fixed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_endpoints_without_a_request() {
        let openapi = r#"{
            "servers": [{ "url": "http://localhost:80/shop/" }],
            "paths": {
                "/users/me": { "get": {}, "delete": {} },
                "/users/{id}": { "get": {}, "parameters": [] },
                "/items/": { "get": {}, "post": {} }
            }
        }"#;
        let request = |send: &str| toml::from_str(&format!("send = '{send}'")).unwrap();
        let requests = [
            request("GET /shop/users/me"),
            request("GET /shop/items?limit=1"),
            request("GET /elsewhere"),
        ];
        let (mut names, total) = unchecked(openapi, &requests).unwrap();
        names.sort();
        assert_eq!(
            names,
            [
                "DELETE /shop/users/me",
                "GET /shop/users/{id}",
                "POST /shop/items/"
            ]
        );
        assert_eq!(total, 5);
    }
}
