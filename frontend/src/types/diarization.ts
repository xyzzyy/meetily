export type DiarizationMode = 'live_plus_post_call' | 'post_call_only' | 'off';
export type OverlapHandling = 'multiple_speakers';
export type DiarizationStatus =
  | 'none'
  | 'provisional'
  | 'final'
  | 'fallback_to_live'
  | 'failed'
  | 'needs_review';

export type SpeakerModel = 'wespeaker' | 'nemotronInt8' | 'nemotronFp16' | 'pyannote';

export interface DiarizationSettings {
  model: SpeakerModel;
  enabled: boolean;
  mode: DiarizationMode;
  showProvisionalLabels: boolean;
  postCallRefinementEnabled: boolean;
  overlapHandling: OverlapHandling;
  speakerReviewEnabled: boolean;
}

export const DEFAULT_DIARIZATION_SETTINGS: DiarizationSettings = {
  model: 'wespeaker',
  enabled: false,
  mode: 'live_plus_post_call',
  showProvisionalLabels: true,
  postCallRefinementEnabled: true,
  overlapHandling: 'multiple_speakers',
  speakerReviewEnabled: true,
};
