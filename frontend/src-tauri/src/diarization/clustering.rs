// diarization/clustering.rs
//
// Online speaker clustering over L2-normalized embeddings.
// Each incoming embedding joins the nearest cluster centroid if cosine
// similarity exceeds the threshold, otherwise starts a new "Speaker N"
// cluster. Centroids are running means, re-normalized after update.

/// Minimum cosine similarity for an embedding to join an existing cluster.
/// Tuned for WeSpeaker CAM++ embeddings; raise to split more aggressively.
pub const CLUSTER_SIMILARITY_THRESHOLD: f32 = 0.55;

/// Minimum cosine similarity for a new cluster to match a saved voice profile.
/// Slightly stricter than intra-meeting clustering to avoid false renames.
pub const PROFILE_MATCH_THRESHOLD: f32 = 0.65;
pub const PROFILE_MATCH_MARGIN: f32 = 0.08;
pub const MAX_TENTATIVE_SPEAKERS: usize = 20;

#[derive(Debug, Clone, PartialEq)]
pub struct ClusterAssignment {
    pub label: String,
    pub profile_id: Option<String>,
    pub confidence: f32,
    pub needs_review: bool,
}

pub struct SpeakerCluster {
    pub centroid: Vec<f32>,
    pub count: usize,
    pub label: String,
    /// Unmatched saved profiles use a stricter threshold than live clusters.
    pub from_profile: bool,
    pub profile_id: Option<String>,
}

pub struct SpeakerClusterer {
    clusters: Vec<SpeakerCluster>,
    anon_speaker_count: usize,
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    // Inputs are L2-normalized, so the dot product is the cosine similarity
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

impl SpeakerClusterer {
    pub fn new() -> Self {
        Self {
            clusters: Vec::new(),
            anon_speaker_count: 0,
        }
    }

    /// Seed the clusterer with a saved voice profile so returning speakers
    /// are recognized by name instead of getting an anonymous label.
    pub fn seed_profile(&mut self, id: &str, name: &str, centroid: Vec<f32>) {
        self.clusters.push(SpeakerCluster {
            centroid,
            count: 0,
            label: name.to_string(),
            from_profile: true,
            profile_id: Some(id.to_string()),
        });
    }

    pub fn assign_detailed(&mut self, embedding: &[f32]) -> ClusterAssignment {
        let best = self
            .clusters
            .iter()
            .enumerate()
            .filter(|(_, cluster)| !cluster.from_profile || cluster.count > 0)
            .map(|(i, c)| (i, cosine_similarity(embedding, &c.centroid)))
            .filter(|(_, similarity)| *similarity >= CLUSTER_SIMILARITY_THRESHOLD)
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));

        let mut profile_matches: Vec<(usize, f32)> = self
            .clusters
            .iter()
            .enumerate()
            .filter(|(_, cluster)| cluster.from_profile && cluster.count == 0)
            .map(|(index, cluster)| (index, cosine_similarity(embedding, &cluster.centroid)))
            .collect();
        profile_matches.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        // A new profile must beat both the next profile and the best live match.
        let profile = profile_matches.first().copied().filter(|&(_, similarity)| {
            let runner_up = profile_matches
                .get(1)
                .map_or(-1.0, |m| m.1)
                .max(best.map_or(-1.0, |m| m.1));
            similarity >= PROFILE_MATCH_THRESHOLD && similarity - runner_up >= PROFILE_MATCH_MARGIN
        });
        if let Some((idx, confidence)) = profile.or(best) {
            return ClusterAssignment {
                label: self.update_cluster(idx, embedding),
                profile_id: self.clusters[idx].profile_id.clone(),
                confidence,
                needs_review: false,
            };
        }

        if self.anon_speaker_count >= MAX_TENTATIVE_SPEAKERS {
            return ClusterAssignment {
                label: "Unknown speaker".into(),
                profile_id: None,
                confidence: 0.0,
                needs_review: true,
            };
        }
        self.anon_speaker_count += 1;
        let label = format!("Speaker {}", self.anon_speaker_count);
        self.clusters.push(SpeakerCluster {
            centroid: embedding.to_vec(),
            count: 1,
            label: label.clone(),
            from_profile: false,
            profile_id: None,
        });
        ClusterAssignment {
            label,
            profile_id: None,
            confidence: 1.0,
            needs_review: false,
        }
    }

    fn update_cluster(&mut self, idx: usize, embedding: &[f32]) -> String {
        let cluster = &mut self.clusters[idx];
        let n = cluster.count as f32;
        for (centroid, value) in cluster.centroid.iter_mut().zip(embedding.iter()) {
            *centroid = (*centroid * n + value) / (n + 1.0);
        }
        let norm = cluster
            .centroid
            .iter()
            .map(|value| value * value)
            .sum::<f32>()
            .sqrt();
        if norm > 0.0 {
            for value in &mut cluster.centroid {
                *value /= norm;
            }
        }
        cluster.count += 1;
        cluster.label.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl SpeakerClusterer {
        fn assign(&mut self, embedding: &[f32]) -> String {
            self.assign_detailed(embedding).label
        }
    }

    fn unit(v: Vec<f32>) -> Vec<f32> {
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.into_iter().map(|x| x / n).collect()
    }

    #[test]
    fn same_voice_same_cluster() {
        let mut c = SpeakerClusterer::new();
        let a = unit(vec![1.0, 0.1, 0.0]);
        let a2 = unit(vec![0.95, 0.15, 0.05]);
        assert_eq!(c.assign(&a), "Speaker 1");
        assert_eq!(c.assign(&a2), "Speaker 1");
    }

    #[test]
    fn different_voice_new_cluster() {
        let mut c = SpeakerClusterer::new();
        let a = unit(vec![1.0, 0.0, 0.0]);
        let b = unit(vec![0.0, 1.0, 0.0]);
        assert_eq!(c.assign(&a), "Speaker 1");
        let second = c.assign_detailed(&b);
        assert_eq!(second.label, "Speaker 2");
    }

    #[test]
    fn last_profile_id_follows_the_last_matched_voice() {
        let mut c = SpeakerClusterer::new();
        c.seed_profile("profile-alice", "Alice", unit(vec![1.0, 0.0, 0.0]));
        let alice = c.assign_detailed(&unit(vec![1.0, 0.02, 0.0]));
        assert_eq!(alice.profile_id.as_deref(), Some("profile-alice"));
        let anonymous = c.assign_detailed(&unit(vec![0.0, 1.0, 0.0]));
        assert_eq!(anonymous.profile_id, None, "an anonymous speaker has no remembered voice");
    }

    #[test]
    fn duplicate_names_keep_the_last_matched_profile() {
        let mut c = SpeakerClusterer::new();
        c.seed_profile("alex-a", "Alex", vec![1.0, 0.0]);
        c.seed_profile("alex-b", "Alex", vec![0.0, 1.0]);
        assert_eq!(c.assign_detailed(&[0.0, 1.0]).profile_id.as_deref(), Some("alex-b"));
        assert_eq!(c.assign_detailed(&[0.0, 1.0]).profile_id.as_deref(), Some("alex-b"));
    }

    #[test]
    fn anonymous_label_collision_does_not_assign_a_profile() {
        let mut c = SpeakerClusterer::new();
        c.seed_profile("saved", "Speaker 1", vec![1.0, 0.0]);
        assert_eq!(c.assign_detailed(&[1.0, 0.0]).profile_id.as_deref(), Some("saved"));
        let collision = c.assign_detailed(&[0.0, 1.0]);
        assert_eq!(collision.label, "Speaker 1");
        assert_eq!(collision.profile_id, None);
    }

    #[test]
    fn ambiguous_saved_profiles_remain_anonymous() {
        let mut clusterer = SpeakerClusterer::new();
        clusterer.seed_profile("alice", "Alice", unit(vec![1.0, 0.0]));
        clusterer.seed_profile("alicia", "Alicia", unit(vec![0.99, 0.01]));
        let assignment = clusterer.assign_detailed(&unit(vec![1.0, 0.0]));
        assert_eq!(assignment.label, "Speaker 1");
        assert_eq!(assignment.profile_id, None);
    }

    #[test]
    fn a_profile_below_threshold_still_counts_for_the_margin() {
        let mut clusterer = SpeakerClusterer::new();
        clusterer.seed_profile("alice", "Alice", unit(vec![0.66, (1.0_f32 - 0.66_f32.powi(2)).sqrt()]));
        clusterer.seed_profile("bob", "Bob", unit(vec![0.64, (1.0_f32 - 0.64_f32.powi(2)).sqrt()]));
        let assignment = clusterer.assign_detailed(&[1.0, 0.0]);
        assert_eq!(assignment.profile_id, None);
        assert_eq!(assignment.label, "Speaker 1");
    }

    #[test]
    fn an_unused_profile_cannot_override_a_better_active_cluster() {
        let mut clusterer = SpeakerClusterer::new();
        assert_eq!(clusterer.assign(&[1.0, 0.0]), "Speaker 1");
        clusterer.seed_profile("alice", "Alice", unit(vec![0.66, (1.0_f32 - 0.66_f32.powi(2)).sqrt()]));
        let assignment = clusterer.assign_detailed(&[1.0, 0.0]);
        assert_eq!(assignment.label, "Speaker 1");
        assert_eq!(assignment.profile_id, None);
        assert_eq!(assignment.confidence, 1.0);
    }

    #[test]
    fn a_distinct_profile_can_win_against_an_active_cluster() {
        let mut clusterer = SpeakerClusterer::new();
        clusterer.assign(&[1.0, 0.0]);
        clusterer.seed_profile("alice", "Alice", vec![0.0, 1.0]);
        let assignment = clusterer.assign_detailed(&[0.0, 1.0]);
        assert_eq!(assignment.profile_id.as_deref(), Some("alice"));
        assert_eq!(assignment.label, "Alice");
    }

    #[test]
    fn pathological_audio_stops_after_twenty_tentative_clusters() {
        let mut clusterer = SpeakerClusterer::new();
        for index in 0..MAX_TENTATIVE_SPEAKERS {
            let mut embedding = vec![0.0; MAX_TENTATIVE_SPEAKERS + 1];
            embedding[index] = 1.0;
            assert!(!clusterer.assign_detailed(&embedding).needs_review);
        }
        let mut extra = vec![0.0; MAX_TENTATIVE_SPEAKERS + 1];
        extra[MAX_TENTATIVE_SPEAKERS] = 1.0;
        let assignment = clusterer.assign_detailed(&extra);
        assert_eq!(assignment.label, "Unknown speaker");
        assert!(assignment.needs_review);
    }
}
