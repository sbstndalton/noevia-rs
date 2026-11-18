//! Loads a fixture card directory into owned bytes for [`model_card_settings::parse`].
#![allow(dead_code, clippy::expect_used, clippy::unwrap_used)]

use model_card_settings::{parse, CardSettings, Inputs, Source};

pub const REV: &str = "0123456789abcdef0123456789abcdef01234567";

#[derive(Default)]
pub struct Card {
    pub readme: Option<Vec<u8>>,
    pub generation_config: Option<Vec<u8>>,
    pub config: Option<Vec<u8>>,
    pub tokenizer_config: Option<Vec<u8>>,
    pub chat_template: Option<Vec<u8>>,
    pub quant_readme: Option<Vec<u8>>,
}

impl Card {
    pub fn load(dir: &str) -> Card {
        let base = format!("{}/tests/fixtures/{dir}", env!("CARGO_MANIFEST_DIR"));
        assert!(std::path::Path::new(&base).is_dir(), "fixture dir {dir}");
        let read = |f: &str| std::fs::read(format!("{base}/{f}")).ok();
        Card {
            readme: read("README.md"),
            generation_config: read("generation_config.json"),
            config: read("config.json"),
            tokenizer_config: read("tokenizer_config.json"),
            chat_template: read("chat_template.jinja"),
            quant_readme: read("QUANT-README.md"),
        }
    }

    pub fn parse_at(&self, rev: &str) -> CardSettings {
        fn s<'a>(b: &'a Option<Vec<u8>>, rev: &'a str) -> Option<Source<'a>> {
            b.as_deref().map(|bytes| Source {
                bytes,
                revision: rev,
            })
        }
        parse(&Inputs {
            readme: s(&self.readme, rev),
            generation_config: s(&self.generation_config, rev),
            config: s(&self.config, rev),
            tokenizer_config: s(&self.tokenizer_config, rev),
            chat_template: s(&self.chat_template, rev),
            quant_readme: s(&self.quant_readme, rev),
        })
    }

    pub fn parse(&self) -> CardSettings {
        self.parse_at(REV)
    }
}
