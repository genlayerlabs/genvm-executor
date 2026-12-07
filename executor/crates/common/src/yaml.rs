#[cfg(test)]
#[path = "yaml_test.rs"]
mod tests;

pub use serde_saphyr::Error;

/// Plain scalars outside YAML 1.2's core schema, such as `yes`, `0123`, `1_000` or `0X1F`, stay
/// strings, as they did under serde_yaml
fn options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        strict_booleans: true,
        leading_zero_numbers_as_strings: true,
        allow_numeric_underscores: false,
        lowercase_radix_prefixes_only: true,
    }
}

pub fn from_str<'de, T: serde::Deserialize<'de>>(input: &'de str) -> Result<T, Error> {
    serde_saphyr::from_str_with_options(input, options())
}

pub fn from_reader<T: serde::de::DeserializeOwned>(reader: impl std::io::Read) -> Result<T, Error> {
    serde_saphyr::from_reader_with_options(reader, options())
}
