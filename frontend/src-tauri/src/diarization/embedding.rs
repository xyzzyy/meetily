// diarization/embedding.rs
//
// Speaker-embedding extraction using the WeSpeaker CAM++ ONNX model
// (input: kaldi fbank features [1, T, 80], output: 192-dim embedding).

use super::fbank::{FbankComputer, NUM_MEL_BINS};
use ort::execution_providers::CPUExecutionProvider;
use ort::inputs;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::TensorRef;
use std::path::Path;

#[derive(thiserror::Error, Debug)]
pub enum EmbeddingError {
    #[error("ONNX Runtime error: {0}")]
    Ort(#[from] ort::Error),
    #[error("Audio too short for embedding extraction")]
    AudioTooShort,
    #[error("Model produced no embedding output")]
    NoOutput,
}

pub struct EmbeddingExtractor {
    session: Session,
    input_name: String,
    output_name: String,
    fbank: FbankComputer,
}

impl EmbeddingExtractor {
    pub fn new(model_path: &Path) -> Result<Self, EmbeddingError> {
        let intra_threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 4))
            .unwrap_or(2);
        let session = Session::builder()?
            .with_execution_providers(vec![CPUExecutionProvider::default().build()])?
            .with_optimization_level(GraphOptimizationLevel::Level3)?
            .with_parallel_execution(false)?
            .with_intra_threads(intra_threads)?
            .commit_from_file(model_path)?;

        // Resolve I/O names dynamically ("feats"/"embs" for WeSpeaker exports)
        let input_name = session
            .inputs
            .first()
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "feats".to_string());
        let output_name = session
            .outputs
            .first()
            .map(|o| o.name.clone())
            .unwrap_or_else(|| "embs".to_string());

        log::info!(
            "Diarization embedding model loaded from {} (input: {}, output: {})",
            model_path.display(),
            input_name,
            output_name
        );

        Ok(Self {
            session,
            input_name,
            output_name,
            fbank: FbankComputer::new(),
        })
    }

    /// Compute an L2-normalized speaker embedding from 16kHz mono f32 samples.
    pub fn compute(&mut self, samples_16k: &[f32]) -> Result<Vec<f32>, EmbeddingError> {
        let features = self.fbank.compute(samples_16k);
        if features.len() < 10 {
            // Fewer than ~100ms of frames produces meaningless embeddings
            return Err(EmbeddingError::AudioTooShort);
        }

        let num_frames = features.len();
        let flat: Vec<f32> = features.into_iter().flatten().collect();
        let feats = ndarray::ArrayView3::from_shape((1, num_frames, NUM_MEL_BINS), &flat)
            .map_err(|_| EmbeddingError::AudioTooShort)?;

        let inputs = inputs![
            self.input_name.as_str() => TensorRef::from_array_view(feats)?,
        ];
        let outputs = self.session.run(inputs)?;

        let embedding = outputs
            .get(self.output_name.as_str())
            .ok_or(EmbeddingError::NoOutput)?
            .try_extract_array::<f32>()?;

        let mut vec: Vec<f32> = embedding.iter().copied().collect();
        let norm = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
        if norm > 0.0 {
            for v in &mut vec {
                *v /= norm;
            }
        }
        Ok(vec)
    }
}
