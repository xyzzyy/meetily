import { useCallback, RefObject } from 'react';
import { MeetingSummary, Transcript } from '@/types';
import { BlockNoteSummaryViewRef } from '@/components/AISummary/BlockNoteSummaryView';
import { toast } from 'sonner';
import { hasVisibleSummaryContent } from '@/lib/summary-content';
import { fetchAllTranscripts, formatMmSs } from './useSummaryGeneration';

interface UseCopyOperationsProps {
  meeting: any;
  /** @deprecated Unused; kept until page-content.tsx stops passing it. */
  transcripts?: Transcript[];
  meetingTitle: string;
  aiSummary: MeetingSummary | null;
  blockNoteSummaryRef: RefObject<BlockNoteSummaryViewRef>;
}

export function useCopyOperations({
  meeting,
  meetingTitle,
  aiSummary,
  blockNoteSummaryRef,
}: UseCopyOperationsProps) {
  const handleCopyTranscript = useCallback(async () => {
    let allTranscripts: Transcript[];
    try {
      allTranscripts = await fetchAllTranscripts(meeting.id);
    } catch (error) {
      console.error('Error fetching all transcripts:', error);
      toast.error('Failed to fetch transcripts for copying');
      return;
    }

    if (!allTranscripts.length) {
      toast.error('No transcripts available to copy');
      return;
    }

    const header = `# Transcript of the Meeting: ${meeting.id} - ${meetingTitle ?? meeting.title}\n\n`;
    const date = `## Date: ${new Date(meeting.created_at).toLocaleDateString()}\n\n`;
    const formatSpeakerPrefix = (transcript: Transcript): string => {
      if (transcript.is_overlap) {
        return 'Multiple speakers: ';
      }

      const speakerLabel = transcript.speaker_label?.trim();
      return speakerLabel ? `${speakerLabel}: ` : '';
    };

    const fullTranscript = allTranscripts
      // Legacy rows omit audio_start_time when serialized; fall back to wall-clock timestamp.
      .map(t => `${t.audio_start_time === undefined ? t.timestamp : `[${formatMmSs(t.audio_start_time)}]`} ${formatSpeakerPrefix(t)}${t.text}  `)
      .join('\n');

    try {
      await navigator.clipboard.writeText(header + date + fullTranscript);
      toast.success("Transcript copied to clipboard");
    } catch (error) {
      console.error('Failed to copy transcript:', error);
      toast.error("Failed to copy transcript");
    }
  }, [meeting, meetingTitle]);

  const handleCopySummary = useCallback(async () => {
    if (!hasVisibleSummaryContent(aiSummary)) {
      toast.error('No summary content available to copy');
      return;
    }
    try {
      let summaryMarkdown = '';

      if (blockNoteSummaryRef.current?.getMarkdown) {
        summaryMarkdown = await blockNoteSummaryRef.current.getMarkdown();
      }

      if (!summaryMarkdown && aiSummary && typeof aiSummary.markdown === 'string') {
        summaryMarkdown = aiSummary.markdown;
      }

      if (!summaryMarkdown && aiSummary) {
        const sections = Object.entries(aiSummary)
          .filter(([key]) => {
            return key !== 'markdown' && key !== 'summary_json' && key !== '_section_order' && key !== 'MeetingName';
          })
          .map(([, section]) => {
            if (section && typeof section === 'object' && 'title' in section && 'blocks' in section) {
              const sectionTitle = `## ${section.title}\n\n`;
              const sectionContent = section.blocks
                .map((block: any) => `- ${block.content}`)
                .join('\n');
              return sectionTitle + sectionContent;
            }
            return '';
          })
          .filter(s => s.trim())
          .join('\n\n');
        summaryMarkdown = sections;
      }

      if (!summaryMarkdown.trim()) {
        console.error('No summary content available to copy');
        toast.error('No summary content available to copy');
        return;
      }

      const header = `# Meeting Summary: ${meetingTitle}\n\n`;
      const metadata = `**Meeting ID:** ${meeting.id}\n**Date:** ${new Date(meeting.created_at).toLocaleDateString('en-US', {
        year: 'numeric',
        month: 'long',
        day: 'numeric',
        hour: '2-digit',
        minute: '2-digit'
      })}\n**Copied on:** ${new Date().toLocaleDateString('en-US', {
        year: 'numeric',
        month: 'long',
        day: 'numeric',
        hour: '2-digit',
        minute: '2-digit'
      })}\n\n---\n\n`;

      const fullMarkdown = header + metadata + summaryMarkdown;
      await navigator.clipboard.writeText(fullMarkdown);

      toast.success("Summary copied to clipboard");
    } catch (error) {
      console.error('Failed to copy summary:', error);
      toast.error("Failed to copy summary");
    }
  }, [aiSummary, meetingTitle, meeting, blockNoteSummaryRef]);

  return {
    handleCopyTranscript,
    handleCopySummary,
  };
}
