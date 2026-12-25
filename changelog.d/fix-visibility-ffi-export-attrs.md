### Fixed

- `cargo fallow visibility` no longer reports `unnecessary-public` or
  `dead-public` on items with `#[napi]`, `#[wasm_bindgen]` or `#[pyclass]`.
  Previously, pairing those attributes with a non-standard derive such as
  `#[derive(Deserialize)]` hid the attribute macro.
