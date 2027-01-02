'use client'

import './globals.css'
import { Source_Sans_3 } from 'next/font/google'
import Sidebar from '@/components/Sidebar'
import { SidebarProvider } from '@/components/Sidebar/SidebarProvider'
import MainContent from '@/components/MainContent'
import { Toaster, toast } from 'sonner'
import "sonner/dist/styles.css"
import { useState, useEffect, useCallback } from 'react'
import dynamic from 'next/dynamic'
import { useTauriEvent } from '@/hooks/useTauriEvent';
import { invoke } from '@tauri-apps/api/core'
import { TooltipProvider } from '@/components/ui/tooltip'
import { RecordingStateProvider } from '@/contexts/RecordingStateContext'
import { OllamaDownloadProvider } from '@/contexts/OllamaDownloadContext'
import { TranscriptProvider } from '@/contexts/TranscriptContext'
import { ConfigProvider, useConfig } from '@/contexts/ConfigContext'
import { OnboardingProvider } from '@/contexts/OnboardingContext'
import { loadBetaFeatures } from '@/types/betaFeatures'
import { DownloadProgressToastProvider } from '@/components/shared/DownloadProgressToast'
import { UpdateCheckProvider } from '@/components/UpdateCheckProvider'
import { RecordingPostProcessingProvider } from '@/contexts/RecordingPostProcessingProvider'
import { ImportDropOverlay } from '@/components/ImportAudio/ImportDropOverlay'
import { ImportDialogProvider } from '@/contexts/ImportDialogContext'
import { EnhancementRunProvider } from '@/contexts/EnhancementRunContext'
import { isAudioExtension, getAudioFormatsDisplayList } from '@/constants/audioFormats'
import { ThemeProvider, useTheme } from '@/contexts/ThemeContext'
import { themeInitScript } from '@/lib/theme'
import { TrayNavigation } from '@/components/TrayNavigation'
import { whenDatabaseReady } from '@/lib/database-ready'

const OnboardingFlow = dynamic(() => import('@/components/onboarding').then(m => m.OnboardingFlow), { ssr: false })
const ImportAudioDialog = dynamic(() => import('@/components/ImportAudio/ImportAudioDialog').then(m => m.ImportAudioDialog), { ssr: false })
const EnhancementDialog = dynamic(() => import('@/components/MeetingDetails/RetranscribeDialog').then(m => m.EnhancementDialog), { ssr: false })

const sourceSans3 = Source_Sans_3({
  subsets: ['latin'],
  weight: ['400', '500', '600', '700'],
  variable: '--font-source-sans-3',
})

function ThemeToaster() {
  const { resolvedTheme } = useTheme();
  return <Toaster theme={resolvedTheme} position="bottom-center" richColors closeButton />;
}

// Module-level component — stable reference across RootLayout re-renders.
// Defined here (not inside RootLayout) so React never sees a new function type
// on re-render, which would cause unmount/remount and break initialization logic.
function ConditionalImportDialog({
  showImportDialog,
  handleImportDialogClose,
  importFilePath,
}: {
  showImportDialog: boolean;
  handleImportDialogClose: (open: boolean) => void;
  importFilePath: string | null;
}) {
  const { betaFeatures } = useConfig();

  // Only mount ImportAudioDialog (and its hooks/listeners) when feature is enabled
  if (!betaFeatures.importAndRetranscribe) {
    return null;
  }

  return (
    <ImportAudioDialog
      open={showImportDialog}
      onOpenChange={handleImportDialogClose}
      preselectedFile={importFilePath}
    />
  );
}

export default function RootLayout({
  children,
}: {
  children: React.ReactNode
}) {
  const [showOnboarding, setShowOnboarding] = useState(false)
  // Wait for the onboarding check so the main page cannot probe audio
  // devices (and trigger macOS permission prompts) before setup.
  const [onboardingChecked, setOnboardingChecked] = useState(false)

  // Import audio state
  const [showDropOverlay, setShowDropOverlay] = useState(false)
  const [showImportDialog, setShowImportDialog] = useState(false)
  const [importFilePath, setImportFilePath] = useState<string | null>(null)

  useEffect(() => {
    // Check onboarding status first
    invoke<{ completed: boolean } | null>('get_onboarding_status')
      .then(async status => {
        // The main app reads the database as soon as it renders.
        if (status?.completed) await whenDatabaseReady()
        setShowOnboarding(!status?.completed)
      })
      .catch((error) => {
        console.error('[Layout] Failed to check onboarding status:', error)
        // Default to showing onboarding if we can't check
        setShowOnboarding(true)
      })
      .finally(() => setOnboardingChecked(true))
  }, [])

  // Disable context menu in production
  useEffect(() => {
    if (process.env.NODE_ENV === 'production') {
      const handleContextMenu = (e: MouseEvent) => e.preventDefault();
      document.addEventListener('contextmenu', handleContextMenu);
      return () => document.removeEventListener('contextmenu', handleContextMenu);
    }
  }, []);
  useTauriEvent('request-recording-toggle', () => {
    if (showOnboarding) {
      toast.error("Please complete setup first", {
        description: "You need to finish onboarding before you can start recording."
      });
    } else {
      window.dispatchEvent(new CustomEvent('start-recording-from-sidebar'));
    }
  });

  useTauriEvent('tauri://drag-enter', () => {
    if (!showOnboarding && loadBetaFeatures().importAndRetranscribe) setShowDropOverlay(true);
  });
  useTauriEvent('tauri://drag-leave', () => {
    if (!showOnboarding) setShowDropOverlay(false);
  });
  useTauriEvent<{ paths: string[] }>('tauri://drag-drop', ({ payload: { paths } }) => {
    if (showOnboarding) return;
    setShowDropOverlay(false);
    // Check if beta features are enabled (read from localStorage directly since we're outside ConfigProvider)
    const betaFeatures = loadBetaFeatures();

    if (!betaFeatures.importAndRetranscribe) {
      toast.error('Beta feature disabled', {
        description: 'Enable "Import Audio & Retranscribe" in Settings > Beta to use this feature.'
      });
      return;
    }

    // Find the first audio file
    const audioFile = paths.find(p => {
      const ext = p.split('.').pop()?.toLowerCase();
      return !!ext && isAudioExtension(ext);
    });

    if (audioFile) {
      setImportFilePath(audioFile);
      setShowImportDialog(true);
    } else if (paths.length > 0) {
      toast.error('Please drop an audio file', {
        description: `Supported formats: ${getAudioFormatsDisplayList()}`
      });
    }
  });

  // Handle import dialog close
  const handleImportDialogClose = useCallback((open: boolean) => {
    setShowImportDialog(open);
    if (!open) {
      setImportFilePath(null);
    }
  }, []);

  // Handler for ImportDialogProvider - opens import dialog from any child component
  const handleOpenImportDialog = useCallback((filePath?: string | null) => {
    setImportFilePath(filePath ?? null);
    setShowImportDialog(true);
  }, []);

  return (
    <html lang="en" suppressHydrationWarning>
      <head>
        <script id="theme-init" dangerouslySetInnerHTML={{ __html: themeInitScript }} />
      </head>
      <body className={`${sourceSans3.variable} font-sans antialiased`}>
        <ThemeProvider>
          <RecordingStateProvider>
            <TranscriptProvider>
              <ConfigProvider>
                <OllamaDownloadProvider>
                  <OnboardingProvider>
                    <UpdateCheckProvider>
                      <SidebarProvider>
                        <TooltipProvider>
                          <RecordingPostProcessingProvider>
                            <TrayNavigation />
                            <ImportDialogProvider onOpen={handleOpenImportDialog}>
                              <EnhancementRunProvider>
                                {/* Download progress toast provider - listens for background downloads */}
                                <DownloadProgressToastProvider />

                                {/* Show onboarding or main app */}
                                {!onboardingChecked ? null : showOnboarding ? (
                                  <OnboardingFlow />
                                ) : (
                                  <div className="flex">
                                    <Sidebar />
                                    <MainContent>{children}</MainContent>
                                  </div>
                                )}
                                {/* Import audio overlay and dialog */}
                                <ImportDropOverlay visible={showDropOverlay} />
                                <ConditionalImportDialog
                                  showImportDialog={showImportDialog}
                                  handleImportDialogClose={handleImportDialogClose}
                                  importFilePath={importFilePath}
                                />
                                <EnhancementDialog />
                              </EnhancementRunProvider>
                            </ImportDialogProvider>
                          </RecordingPostProcessingProvider>
                        </TooltipProvider>
                      </SidebarProvider>
                    </UpdateCheckProvider>
                  </OnboardingProvider>

                </OllamaDownloadProvider>
              </ConfigProvider>
            </TranscriptProvider>
          </RecordingStateProvider>

          <ThemeToaster />
        </ThemeProvider>
      </body>
    </html>
  )
}
