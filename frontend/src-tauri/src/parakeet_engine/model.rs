use ndarray::{Array, Array1, Array2, Array3, ArrayD, ArrayViewD, Axis, IxDyn};
use once_cell::sync::Lazy;
use ort::execution_providers::CPUExecutionProvider;
use ort::inputs;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::TensorRef;
use regex::Regex;

use std::fs;
use std::path::Path;

pub type DecoderState = (Array3<f32>, Array3<f32>);

const SUBSAMPLING_FACTOR: usize = 8;
const WINDOW_SIZE: f32 = 0.01;
const MAX_TOKENS_PER_STEP: usize = 3;
const TDT_DURATIONS: [usize; 5] = [0, 1, 2, 3, 4];

static DECODE_SPACE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\A\s|\s\B|(\s)\b").expect("the pattern is valid"));

#[derive(Debug, Clone)]
pub struct TimestampedResult {
    pub text: String,
    pub timestamps: Vec<f32>,
    pub tokens: Vec<String>,
}

#[derive(thiserror::Error, Debug)]
pub enum ParakeetError {
    #[error("ORT error")]
    Ort(#[from] ort::Error),
    #[error("I/O error")]
    Io(#[from] std::io::Error),
    #[error("ndarray shape error")]
    Shape(#[from] ndarray::ShapeError),
    #[error("Model input not found: {0}")]
    InputNotFound(String),
    #[error("Model output not found: {0}")]
    OutputNotFound(String),
    #[error("Failed to get tensor shape for input: {0}")]
    TensorShape(String),
    #[error("ONNX Runtime unavailable: {0}")]
    RuntimeUnavailable(String),
}

pub struct ParakeetModel {
    encoder: Session,
    decoder_joint: Session,
    preprocessor: Session,
    vocab: Vec<String>,
    blank_idx: i32,
    vocab_size: usize,
}

impl ParakeetModel {
    pub fn new<P: AsRef<Path>>(model_dir: P, quantized: bool) -> Result<Self, ParakeetError> {
        let dir = model_dir.as_ref();
        // Load all three ONNX sessions concurrently. ONNX Runtime picks the thread count:
        // a fixed 8 threads was slower than its default in an M-series benchmark.
        let (encoder, decoder_joint, preprocessor) = std::thread::scope(|scope| {
            let enc = scope.spawn(|| Self::init_session(dir, "encoder-model", quantized));
            let dec = scope.spawn(|| Self::init_session(dir, "decoder_joint-model", quantized));
            let pre = scope.spawn(|| Self::init_session(dir, "nemo128", false));
            (
                enc.join().unwrap_or_else(|_| Err(ParakeetError::OutputNotFound("encoder thread panicked".into()))),
                dec.join().unwrap_or_else(|_| Err(ParakeetError::OutputNotFound("decoder thread panicked".into()))),
                pre.join().unwrap_or_else(|_| Err(ParakeetError::OutputNotFound("preprocessor thread panicked".into()))),
            )
        });
        let encoder = encoder?;
        let decoder_joint = decoder_joint?;
        let preprocessor = preprocessor?;

        let (vocab, blank_idx) = Self::load_vocab(dir)?;
        let vocab_size = vocab.len();

        log::info!(
            "Loaded Parakeet vocabulary with {} tokens, blank_idx={}",
            vocab_size,
            blank_idx
        );

        Ok(Self {
            encoder,
            decoder_joint,
            preprocessor,
            vocab,
            blank_idx,
            vocab_size,
        })
    }

    fn init_session<P: AsRef<Path>>(
        model_dir: P,
        model_name: &str,
        try_quantized: bool,
    ) -> Result<Session, ParakeetError> {
        crate::ensure_onnx_runtime_available()
            .map_err(|error| ParakeetError::RuntimeUnavailable(error.to_string()))?;

        let providers = vec![CPUExecutionProvider::default().build()];

        let model_filename = if try_quantized {
            let q = format!("{model_name}.int8.onnx");
            if model_dir.as_ref().join(&q).exists() { q } else { format!("{model_name}.onnx") }
        } else {
            format!("{model_name}.onnx")
        };
        log::info!("Loading Parakeet model from {model_filename}...");

        let builder = Session::builder()?
            .with_optimization_level(GraphOptimizationLevel::Level3)?
            .with_execution_providers(providers)?
            .with_parallel_execution(false)?;

        let session = builder.commit_from_file(model_dir.as_ref().join(&model_filename))?;

        Ok(session)
    }

    fn load_vocab<P: AsRef<Path>>(model_dir: P) -> Result<(Vec<String>, i32), ParakeetError> {
        let vocab_path = model_dir.as_ref().join("vocab.txt");
        let content = fs::read_to_string(vocab_path)?;

        let mut max_id = 0;
        let mut tokens_with_ids: Vec<(String, usize)> = Vec::new();
        let mut blank_idx: Option<usize> = None;

        for line in content.lines() {
            let parts: Vec<&str> = line.trim_end().split(' ').collect();
            if parts.len() >= 2 {
                let token = parts[0].to_string();
                if let Ok(id) = parts[1].parse::<usize>() {
                    if token == "<blk>" {
                        blank_idx = Some(id);
                    }
                    tokens_with_ids.push((token, id));
                    max_id = max_id.max(id);
                }
            }
        }

        // Create vocab vector with \u2581 replaced with space
        let mut vocab = vec![String::new(); max_id + 1];
        for (token, id) in tokens_with_ids {
            vocab[id] = token.replace('\u{2581}', " ");
        }

        let blank_idx = blank_idx.ok_or_else(|| {
            ParakeetError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Missing <blk> token in vocabulary",
            ))
        })? as i32;

        Ok((vocab, blank_idx))
    }

    pub fn preprocess(
        &mut self,
        waveforms: &ArrayViewD<f32>,
        waveforms_lens: &ArrayViewD<i64>,
    ) -> Result<(ArrayD<f32>, ArrayD<i64>), ParakeetError> {
        let inputs = inputs![
            "waveforms" => TensorRef::from_array_view(waveforms.view())?,
            "waveforms_lens" => TensorRef::from_array_view(waveforms_lens.view())?,
        ];
        let outputs = self.preprocessor.run(inputs)?;

        let features = outputs
            .get("features")
            .ok_or_else(|| ParakeetError::OutputNotFound("features".to_string()))?
            .try_extract_array()?;
        let features_lens = outputs
            .get("features_lens")
            .ok_or_else(|| ParakeetError::OutputNotFound("features_lens".to_string()))?
            .try_extract_array()?;

        Ok((features.to_owned(), features_lens.to_owned()))
    }

    pub fn encode(
        &mut self,
        audio_signal: &ArrayViewD<f32>,
        length: &ArrayViewD<i64>,
    ) -> Result<(ArrayD<f32>, ArrayD<i64>), ParakeetError> {
        let inputs = inputs![
            "audio_signal" => TensorRef::from_array_view(audio_signal.view())?,
            "length" => TensorRef::from_array_view(length.view())?,
        ];
        let outputs = self.encoder.run(inputs)?;

        let encoder_output = outputs
            .get("outputs")
            .ok_or_else(|| ParakeetError::OutputNotFound("outputs".to_string()))?
            .try_extract_array()?;
        let encoded_lengths = outputs
            .get("encoded_lengths")
            .ok_or_else(|| ParakeetError::OutputNotFound("encoded_lengths".to_string()))?
            .try_extract_array()?;

        let encoder_output = encoder_output.permuted_axes(IxDyn(&[0, 2, 1]));

        Ok((encoder_output.to_owned(), encoded_lengths.to_owned()))
    }

    pub fn create_decoder_state(&self) -> Result<DecoderState, ParakeetError> {
        let zero_state = |name: &str| -> Result<Array3<f32>, ParakeetError> {
            let shape = self
                .decoder_joint
                .inputs
                .iter()
                .find(|input| input.name == name)
                .ok_or_else(|| ParakeetError::InputNotFound(name.to_string()))?
                .input_type
                .tensor_shape()
                .ok_or_else(|| ParakeetError::TensorShape(name.to_string()))?;
            Ok(Array::zeros((shape[0] as usize, 1, shape[2] as usize)))
        };
        Ok((zero_state("input_states_1")?, zero_state("input_states_2")?))
    }

    fn decode_sequence(
        &mut self,
        encodings: &ArrayViewD<f32>, // [time_steps, 1024]
        encodings_len: usize,
    ) -> Result<(Vec<i32>, Vec<usize>), ParakeetError> {
        let mut prev_state = self.create_decoder_state()?;
        let mut tokens = Vec::new();
        let mut timestamps = Vec::new();
        let mut t = 0;
        let mut emitted_tokens = 0;
        let enc_dim = encodings.shape().get(1).copied().unwrap_or(0);
        let target_len_arr = ndarray::ArrayView1::from(&[1i32][..]);
        let mut scratch_enc = Vec::with_capacity(enc_dim);

        while t < encodings_len {
            let encoder_step = encodings.slice(ndarray::s![t, ..]);
            let enc_slice: &[f32] = if let Some(s) = encoder_step.as_slice() {
                s
            } else {
                scratch_enc.clear();
                scratch_enc.extend(encoder_step.iter().copied());
                &scratch_enc
            };
            let encoder_view =
                ndarray::ArrayView3::from_shape((1, enc_dim, 1), enc_slice)?;
            let target_token = tokens.last().copied().unwrap_or(self.blank_idx);
            let target_buf = [target_token];
            let targets_view = ndarray::ArrayView2::from_shape((1, 1), &target_buf)?;

            let inputs = inputs![
                "encoder_outputs" => TensorRef::from_array_view(encoder_view)?,
                "targets" => TensorRef::from_array_view(targets_view)?,
                "target_length" => TensorRef::from_array_view(target_len_arr)?,
                "input_states_1" => TensorRef::from_array_view(prev_state.0.view())?,
                "input_states_2" => TensorRef::from_array_view(prev_state.1.view())?,
            ];

            let outputs = self.decoder_joint.run(inputs)?;
            let logits = outputs
                .get("outputs")
                .ok_or_else(|| ParakeetError::OutputNotFound("outputs".to_string()))?
                .try_extract_array::<f32>()?;
            let vocab_logits_slice = logits.as_slice().ok_or_else(|| {
                ParakeetError::Shape(ndarray::ShapeError::from_kind(
                    ndarray::ErrorKind::IncompatibleShape,
                ))
            })?;

            // TDT models append duration scores to the vocabulary scores.
            let (vocab_logits, duration_logits) = vocab_logits_slice.split_at(self.vocab_size);

            let token = vocab_logits
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
                .map(|(idx, _)| idx as i32)
                .unwrap_or(self.blank_idx);

            // Only extract & copy LSTM states on non-blank emissions (skips 60-80% of copies).
            if token != self.blank_idx {
                let state1 = outputs
                    .get("output_states_1")
                    .ok_or_else(|| ParakeetError::OutputNotFound("output_states_1".to_string()))?
                    .try_extract_array::<f32>()?
                    .to_owned()
                    .into_dimensionality::<ndarray::Ix3>()?;
                let state2 = outputs
                    .get("output_states_2")
                    .ok_or_else(|| ParakeetError::OutputNotFound("output_states_2".to_string()))?
                    .try_extract_array::<f32>()?
                    .to_owned()
                    .into_dimensionality::<ndarray::Ix3>()?;
                prev_state = (state1, state2);
                tokens.push(token);
                timestamps.push(t);
                emitted_tokens += 1;
            }

            // Advance by the model's predicted duration (frames to skip).
            let dur_idx = duration_logits
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
                .map(|(idx, _)| idx)
                .unwrap_or(0);
            let mut skip = TDT_DURATIONS.get(dur_idx).copied().unwrap_or(1);

            // Ensure forward progress on blank-with-zero-duration, and cap
            // same-frame emissions to avoid runaway repetition.
            if skip == 0 && (token == self.blank_idx || emitted_tokens >= MAX_TOKENS_PER_STEP) {
                skip = 1;
            }
            if skip > 0 {
                t += skip;
                emitted_tokens = 0;
            }
        }

        Ok((tokens, timestamps))
    }

    fn decode_tokens(&self, ids: Vec<i32>, timestamps: Vec<usize>) -> TimestampedResult {
        let tokens: Vec<String> = ids
            .iter()
            .map(|&id| self.vocab[id as usize].clone())
            .collect();

        let text = DECODE_SPACE_RE
            .replace_all(&tokens.join(""), |caps: &regex::Captures| {
                if caps.get(1).is_some() {
                    " "
                } else {
                    ""
                }
            })
            .to_string();

        let float_timestamps: Vec<f32> = timestamps
            .iter()
            .map(|&t| WINDOW_SIZE * SUBSAMPLING_FACTOR as f32 * t as f32)
            .collect();

        TimestampedResult {
            text,
            timestamps: float_timestamps,
            tokens,
        }
    }

    pub fn transcribe_samples(
        &mut self,
        samples: Vec<f32>,
    ) -> Result<TimestampedResult, ParakeetError> {
        // The model takes a batch; each request is a batch of one.
        let samples_len = samples.len();
        let waveforms = Array2::from_shape_vec((1, samples_len), samples)?.into_dyn();
        let waveforms_lens = Array1::from_vec(vec![samples_len as i64]).into_dyn();

        let (features, features_lens) =
            self.preprocess(&waveforms.view(), &waveforms_lens.view())?;
        let (encoder_out, encoder_out_lens) =
            self.encode(&features.view(), &features_lens.view())?;

        let (tokens, timestamps) = self.decode_sequence(
            &encoder_out.index_axis(Axis(0), 0),
            encoder_out_lens[[0]] as usize,
        )?;
        Ok(self.decode_tokens(tokens, timestamps))
    }
}
