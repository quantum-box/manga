//! Paid episodes: which parts are readable before purchase.
//!
//! They are stored under `paid/`, never `episodes/`, so the free routes, the
//! iOS catalog and an older server version cannot serve them by mistake.
use crate::{Block, Episode};
use serde::{Deserialize, Serialize};

/// Tax-included price of one episode. Clients never choose the amount.
pub const PRICE_YEN: u32 = 60;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaidEpisode {
    /// Leading blocks that anyone may read.
    pub preview_blocks: usize,
    #[serde(flatten)]
    pub episode: Episode,
}

#[derive(Debug, PartialEq)]
pub enum ImageAccess {
    Public,
    /// Readable by this buyer only: must not enter a shared cache.
    Buyer,
    Denied,
}

fn has_image(blocks: &[Block], name: &str) -> bool {
    blocks
        .iter()
        .any(|b| matches!(b, Block::Image { src, .. } if src == name))
}

impl PaidEpisode {
    fn split(&self) -> (&[Block], &[Block]) {
        self.episode
            .blocks
            .split_at(self.preview_blocks.min(self.episode.blocks.len()))
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        let (preview, locked) = self.split();
        let any_image = |blocks: &[Block]| blocks.iter().any(|b| matches!(b, Block::Image { .. }));
        if !any_image(preview) || !any_image(locked) {
            return Err("Both the preview and the paid part need an image");
        }
        let Some(cover) = self.episode.cover.as_deref() else {
            return Err("A paid episode needs a cover");
        };
        let exposed = has_image(locked, cover)
            || preview
                .iter()
                .any(|b| matches!(b, Block::Image { src, .. } if has_image(locked, src)));
        if exposed {
            return Err("A paid image is also used in the cover or preview");
        }
        Ok(())
    }

    pub fn image_access(&self, name: &str, purchased: bool) -> ImageAccess {
        let (preview, locked) = self.split();
        // Checked first, so a paid image stays paid even if it is also a cover.
        if has_image(locked, name) {
            if purchased {
                ImageAccess::Buyer
            } else {
                ImageAccess::Denied
            }
        } else if self.episode.cover.as_deref() == Some(name) || has_image(preview, name) {
            ImageAccess::Public
        } else {
            ImageAccess::Denied
        }
    }

    /// What the reader receives. Without a purchase the paid blocks are absent.
    pub fn reader_json(&self, purchased: bool) -> serde_json::Result<serde_json::Value> {
        let mut value = serde_json::to_value(&self.episode)?;
        if !purchased {
            value["blocks"] = serde_json::to_value(self.split().0)?;
        }
        value["access"] = serde_json::json!({"priceYen": PRICE_YEN, "purchased": purchased});
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paid(preview_blocks: usize, cover: &str) -> PaidEpisode {
        serde_json::from_value(serde_json::json!({
            "previewBlocks": preview_blocks, "title": "作品", "cover": cover,
            "blocks": [
                {"type": "image", "src": "free.png", "alt": "試し読み"},
                {"type": "caption", "text": "ここから有料"},
                {"type": "image", "src": "secret.png", "alt": "続き"}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn unpurchased_reader_gets_no_trace_of_the_paid_part() {
        let ep = paid(1, "cover.jpg");
        let json = ep.reader_json(false).unwrap();
        assert_eq!(json["blocks"].as_array().unwrap().len(), 1);
        assert!(!json.to_string().contains("secret"));
        assert!(!json.to_string().contains("ここから有料"));
        assert_eq!(json["access"]["priceYen"], 60);
        assert_eq!(ep.image_access("free.png", false), ImageAccess::Public);
        assert_eq!(ep.image_access("cover.jpg", false), ImageAccess::Public);
        assert_eq!(ep.image_access("secret.png", false), ImageAccess::Denied);
    }

    #[test]
    fn buyer_gets_everything_but_unlisted_images() {
        let ep = paid(1, "cover.jpg");
        let json = ep.reader_json(true).unwrap();
        assert_eq!(json["blocks"].as_array().unwrap().len(), 3);
        assert_eq!(ep.image_access("secret.png", true), ImageAccess::Buyer);
        assert_eq!(ep.image_access("unlisted.png", true), ImageAccess::Denied);
    }

    #[test]
    fn rejects_episodes_that_would_leak_or_sell_nothing() {
        assert!(paid(1, "cover.jpg").validate().is_ok());
        for preview in [0, 3, 99] {
            assert!(paid(preview, "cover.jpg").validate().is_err());
        }
        let leaking = paid(1, "secret.png");
        assert!(leaking.validate().is_err());
        assert_eq!(
            leaking.image_access("secret.png", false),
            ImageAccess::Denied
        );
        let mut repeated = paid(1, "cover.jpg");
        repeated.episode.blocks[0] = Block::Image {
            src: "secret.png".into(),
            alt: "".into(),
        };
        assert!(repeated.validate().is_err());
    }
}
