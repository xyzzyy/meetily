import { useCallback, RefObject } from 'react';
import { MeetingMetadata, MeetingSummary, Transcript } from '@/types';
import { BlockNoteSummaryViewRef } from '@/components/AISummary/BlockNoteSummaryView';
import { toast } from 'sonner';
import { transcriptService } from '@/services/transcriptService';
import { hasVisibleSummaryContent } from '@/lib/summary-content';

interface UseCopyOperationsProps {
  meeting: MeetingMetadata;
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
    const allTranscripts = await transcriptService.getAllTranscripts(meeting.id).catch(error => {
      console.error('Error fetching transcripts:', error);
      toast.error('Failed to fetch transcripts for copying');
      return [];
    });
    if (!allTranscripts.length) {
      toast.error('No transcripts available to copy');
      return;
    }

    // Format timestamps as recording-relative [MM:SS] instead of wall-clock time
    const formatTime = (seconds: number | undefined, fallbackTimestamp: string): string => {
      if (seconds === undefined) {
        // For old transcripts without audio_start_time, use wall-clock time
        return fallbackTimestamp;
      }
      const totalSecs = Math.floor(seconds);
      const mins = Math.floor(totalSecs / 60);
      const secs = totalSecs % 60;
      return `[${mins.toString().padStart(2, '0')}:${secs.toString().padStart(2, '0')}]`;
    };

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
      .map(t => `${formatTime(t.audio_start_time, t.timestamp)} ${formatSpeakerPrefix(t)}${t.text}  `)
      .join('\n');

    try {
      await navigator.clipboard.writeText(header + date + fullTranscript);
      toast.success("Transcript copied to clipboard");
    } catch (error) {
      console.error('Failed to copy transcript:', error);
      toast.error("Failed to copy transcript");
    }
  }, [meeting, meetingTitle]);

  // Copy summary to clipboard
  const handleCopySummary = useCallback(async () => {
    if (!hasVisibleSummaryContent(aiSummary)) {
      toast.error('No summary content available to copy');
      return;
    }
    try {
      let summaryMarkdown = await blockNoteSummaryRef.current?.getMarkdown?.();
      if (!summaryMarkdown && typeof aiSummary?.markdown === 'string') summaryMarkdown = aiSummary.markdown;
      if (!summaryMarkdown && aiSummary) {
        summaryMarkdown = Object.entries(aiSummary)
          .filter(([key]) => {
            // Skip non-section keys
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
      }
      if (!summaryMarkdown?.trim()) {
        toast.error('No summary content available to copy');
        return;
      }

      // Build metadata header
      const header = `# Meeting Summary: ${meetingTitle}\n\n`;
      const formatDate = (date: Date) => date.toLocaleDateString('en-US', {
        year: 'numeric', month: 'long', day: 'numeric', hour: '2-digit', minute: '2-digit',
      });
      const metadata = `**Meeting ID:** ${meeting.id}\n**Date:** ${formatDate(new Date(meeting.created_at))}\n**Copied on:** ${formatDate(new Date())}\n\n---\n\n`;
      await navigator.clipboard.writeText(header + metadata + summaryMarkdown);
      toast.success("Summary copied to clipboard");
    } catch (error) {
      console.error('❌ Failed to copy summary:', error);
      toast.error("Failed to copy summary");
    }
  }, [aiSummary, meetingTitle, meeting, blockNoteSummaryRef]);

  return {
    handleCopyTranscript,
    handleCopySummary,
  };
}
