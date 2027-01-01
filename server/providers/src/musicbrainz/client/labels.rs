//! Label metadata reads. Search escapes text; browse keeps exact editions.

use super::*;
use crate::musicbrainz::models::{LabelBrowsePage, MbLabel};

impl MusicBrainzView {
    /// Search label names and aliases without interpreting user query operators.
    pub async fn search_labels_text(
        &self,
        text: &str,
        limit: u32,
        offset: u32,
    ) -> Result<SearchPage<MbLabel>, ProviderError> {
        self.search_text(
            text,
            |term, words| format!("label:{term}^3 OR alias:{term}^2 OR {words}"),
            TextPage {
                entity: "label",
                array_key: "labels",
                limit,
                offset,
                term: SearchTerm::Typed,
                criticality: Criticality::IdentityCritical,
            },
        )
        .await
    }

    /// One label's identity; failures never masquerade as an empty catalogue.
    pub async fn lookup_label(&self, mbid: &str) -> Result<Option<Lookup<MbLabel>>, ProviderError> {
        self.lookup("label", mbid, &[], Criticality::IdentityCritical)
            .await
    }

    /// One bounded page of editions issued by this label, including co-labels.
    pub async fn browse_label_releases(
        &self,
        mbid: &str,
        limit: u32,
        offset: u32,
    ) -> Result<LabelBrowsePage, ProviderError> {
        let params = vec![
            ("label".to_owned(), normalize_mb_id(mbid)),
            (
                "inc".to_owned(),
                "artist-credits+labels+release-groups".to_owned(),
            ),
            ("limit".to_owned(), limit.min(MAX_PAGE_LIMIT).to_string()),
            ("offset".to_owned(), offset.to_string()),
        ];
        match self
            .get(
                vec!["release".to_owned()],
                params,
                Criticality::IdentityCritical,
            )
            .await?
        {
            WireOutcome::Found(reply) => decode_json(&reply),
            WireOutcome::Missing => Ok(LabelBrowsePage {
                count: 0,
                releases: Vec::new(),
            }),
            WireOutcome::Degraded => Err(refused(503)),
            WireOutcome::Redirect { status, .. } => Err(refused(status)),
        }
    }
}
