# Device Web Console sources

The four HTML fragments are the editable sources for the shared page head,
login form, first-login password form and dashboard. They were recovered from
the previous gzip word arrays. Keep the common head open and each body starting
with `</head>` because the HTTP runtime streams two consecutive gzip members.

Cargo invokes `generate.py` when the Gienah Node `web` feature is enabled. The generator uses Python
3.9+ standard libraries and writes aligned Rust gzip arrays in Cargo's
`OUT_DIR`. Their Xtensa sections remain in Flash XIP. No generated array is
tracked alongside the HTML sources.

Use `<!-- @if mqtt -->` and `<!-- @endif -->` in markup and their JavaScript
comment forms `/* @if mqtt */` and `/* @endif */` inside scripts. An optional
`@else` selects the disabled-service variant. The feature names `mqtt` and
`ota` match Cargo.

Run the asset tests from the repository root.

```sh
python3 -B embedded/apps/node/assets/test_generate.py
cargo test -p gienah-node --features web
cargo test -p gienah-node --features web,mqtt,ota
```
