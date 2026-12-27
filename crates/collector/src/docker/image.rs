//! The image each container runs, reported so the hub can tell when a
//! container was updated.

use std::collections::{HashMap, HashSet};
use std::future::Future;

use bollard::errors::Error as DockerError;
use bollard::models::{ContainerSummary, ImageInspect};
use loghub_proto::ImageInfo;

const VERSION_LABEL: &str = "org.opencontainers.image.version";

/// Reference and id from a list entry; the version is filled in from
/// [`Versions`]. A bare `sha256:…` reference (its tag now names another
/// image) is kept as it is.
pub fn summary_image(c: &ContainerSummary) -> Option<ImageInfo> {
    let id = c.image_id.clone().filter(|id| !id.is_empty())?;
    Some(ImageInfo {
        reference: c.image.clone().unwrap_or_else(|| id.clone()),
        id,
        version: None,
    })
}

fn version_label(image: ImageInspect) -> Option<String> {
    image
        .config?
        .labels?
        .remove(VERSION_LABEL)
        .filter(|v| !v.is_empty())
}

/// Version label per image id. An id always names the same content, so each
/// is inspected once.
#[derive(Default)]
pub struct Versions(HashMap<String, Option<String>>);

impl Versions {
    /// The cached label, else the one `inspect` finds. A failed inspect
    /// counts as no label and is tried again on the next list.
    pub async fn get<F>(&mut self, id: &str, inspect: impl FnOnce() -> F) -> Option<String>
    where
        F: Future<Output = Result<ImageInspect, DockerError>>,
    {
        if let Some(version) = self.0.get(id) {
            return version.clone();
        }
        let version = match inspect().await {
            Ok(image) => version_label(image),
            Err(e) => {
                tracing::debug!(image = id, error = %e, "cannot inspect image");
                return None;
            }
        };
        self.0.insert(id.to_owned(), version.clone());
        version
    }

    /// Forgets the images no container uses.
    pub fn retain(&mut self, ids: &HashSet<&str>) {
        self.0.retain(|id, _| ids.contains(id.as_str()));
    }
}

#[cfg(test)]
mod tests {
    use bollard::models::ImageConfig;

    use super::*;

    fn summary(image: Option<&str>, id: Option<&str>) -> ContainerSummary {
        ContainerSummary {
            image: image.map(Into::into),
            image_id: id.map(Into::into),
            ..Default::default()
        }
    }

    fn inspect(version: Option<&str>) -> ImageInspect {
        ImageInspect {
            config: Some(ImageConfig {
                labels: version.map(|v| HashMap::from([(VERSION_LABEL.into(), v.into())])),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn reference_and_id_come_from_the_list_entry() {
        let got = summary_image(&summary(Some("jellyfin/jellyfin:latest"), Some("sha256:a")));
        assert_eq!(
            got,
            Some(ImageInfo {
                reference: "jellyfin/jellyfin:latest".into(),
                id: "sha256:a".into(),
                version: None,
            })
        );
        let bare = summary_image(&summary(Some("sha256:a"), Some("sha256:a"))).unwrap();
        assert_eq!(bare.reference, "sha256:a");
        assert_eq!(summary_image(&summary(Some("x"), None)), None);
        assert_eq!(summary_image(&summary(Some("x"), Some(""))), None);
    }

    #[tokio::test]
    async fn the_version_label_is_read_once_per_image() {
        let mut versions = Versions::default();
        let got = versions
            .get("sha256:a", || async { Ok(inspect(Some("1.2"))) })
            .await;
        assert_eq!(got.as_deref(), Some("1.2"));
        let cached = versions
            .get("sha256:a", || async { panic!("inspected twice") })
            .await;
        assert_eq!(cached.as_deref(), Some("1.2"));

        let none = versions
            .get("sha256:b", || async { Ok(inspect(None)) })
            .await;
        assert_eq!(none, None);
        let failed = versions
            .get("sha256:c", || async {
                Err(DockerError::DockerResponseServerError {
                    status_code: 404,
                    message: "no such image".into(),
                })
            })
            .await;
        assert_eq!(failed, None);
        let retried = versions
            .get("sha256:c", || async { Ok(inspect(Some("2"))) })
            .await;
        assert_eq!(retried.as_deref(), Some("2"));

        versions.retain(&HashSet::from(["sha256:b"]));
        let fresh = versions
            .get("sha256:a", || async { Ok(inspect(Some("1.3"))) })
            .await;
        assert_eq!(fresh.as_deref(), Some("1.3"));
    }
}
