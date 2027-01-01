import React, { useState, useEffect } from 'react';
import { Download, AlertCircle, Loader2 } from 'lucide-react';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from './ui/dialog';
import { Button } from './ui/button';
import type { UpdateInfo, UpdateProgress } from '@/services/updateService';
import { check, Update } from '@tauri-apps/plugin-updater';
import { relaunch } from '@tauri-apps/plugin-process';
import { toast } from 'sonner';

interface UpdateDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  updateInfo: UpdateInfo | null;
}

const formatDate = (dateString?: string) => {
  if (!dateString) return '';
  try {
    return new Date(dateString).toLocaleDateString();
  } catch {
    return dateString;
  }
};

const formatBytes = (bytes: number): string => {
  if (bytes === 0) return '0 Bytes';
  const sizes = ['Bytes', 'KB', 'MB', 'GB'];
  const i = Math.floor(Math.log(bytes) / Math.log(1024));
  return `${Math.round((bytes / Math.pow(1024, i)) * 100) / 100} ${sizes[i]}`;
};

export function UpdateDialog({ open, onOpenChange, updateInfo }: UpdateDialogProps) {
  const [isDownloading, setIsDownloading] = useState(false);
  const [progress, setProgress] = useState<UpdateProgress | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [update, setUpdate] = useState<Update | null>(null);

  useEffect(() => {
    setIsDownloading(false);
    setProgress(null);
    setError(null);
    if (!open || !updateInfo?.available) {
      setUpdate(null);
      return;
    }

    let cancelled = false;
    check()
      .then(result => {
        if (cancelled) return;
        if (result?.available) setUpdate(result);
        else setError('Update no longer available');
      })
      .catch(err => {
        if (cancelled) return;
        console.error('Failed to get update object:', err);
        setError(`Failed to prepare update: ${err.message || 'Unknown error'}`);
      });
    return () => { cancelled = true; };
  }, [open, updateInfo]);

  const handleOpenChange = (newOpen: boolean) => {
    if (!newOpen && isDownloading) return;
    onOpenChange(newOpen);
  };

  const blockWhileDownloading = (event: Event) => {
    if (isDownloading) event.preventDefault();
  };

  const handleDownloadAndInstall = async () => {
    let updateToUse = update;
    if (!updateToUse) {
      try {
        const result = await check();
        if (!result?.available) {
          setError('Update not available');
          return;
        }
        updateToUse = result;
        setUpdate(result);
      } catch (err: any) {
        setError(`Failed to get update: ${err.message || 'Unknown error'}`);
        return;
      }
    }

    setIsDownloading(true);
    setError(null);
    setProgress({ downloaded: 0, total: 0, percentage: 0 });

    try {
      let downloaded = 0;
      let total = 0;
      await updateToUse.downloadAndInstall(event => {
        if (event.event === 'Started') {
          total = event.data.contentLength || 0;
          setProgress({ downloaded: 0, total, percentage: 0 });
        } else if (event.event === 'Progress') {
          downloaded += event.data.chunkLength || 0;
          setProgress({ downloaded, total, percentage: total > 0 ? Math.round((downloaded / total) * 100) : 0 });
        } else if (event.event === 'Finished') {
          setProgress({ downloaded: total, total, percentage: 100 });
        }
      });

      toast.success('Update installed successfully. The app will restart...');
      setIsDownloading(false);
      onOpenChange(false);
      await relaunch();
    } catch (err: any) {
      console.error('Update failed:', err);
      const message = err.message || 'Failed to download or install update';
      setError(message);
      setIsDownloading(false);
      toast.error(`Update failed: ${err.message || 'Unknown error'}`);
    }
  };

  if (!updateInfo?.available) return null;

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogContent
        className="sm:max-w-[500px]"
        onEscapeKeyDown={blockWhileDownloading}
        onInteractOutside={blockWhileDownloading}
      >
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            {isDownloading ? (
              <><Loader2 className="h-5 w-5 animate-spin text-blue-600 dark:text-blue-400" />Downloading Update</>
            ) : error ? (
              <><AlertCircle className="h-5 w-5 text-red-600 dark:text-red-400" />Update Error</>
            ) : (
              <><Download className="h-5 w-5 text-blue-600 dark:text-blue-400" />Update Available</>
            )}
          </DialogTitle>
          <DialogDescription>
            {isDownloading
              ? 'Downloading the latest version...'
              : error
              ? 'An error occurred while updating'
              : `A new version (${updateInfo.version}) is available`}
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-4 py-4">
          {!isDownloading && !error && (
            <>
              <div className="space-y-2 text-sm">
                <div className="flex justify-between">
                  <span className="text-muted-foreground">Current Version:</span>
                  <span className="font-medium">{updateInfo.currentVersion}</span>
                </div>
                <div className="flex justify-between">
                  <span className="text-muted-foreground">New Version:</span>
                  <span className="font-medium text-blue-600 dark:text-blue-400">{updateInfo.version}</span>
                </div>
                {updateInfo.date && (
                  <div className="flex justify-between">
                    <span className="text-muted-foreground">Release Date:</span>
                    <span className="font-medium">{formatDate(updateInfo.date)}</span>
                  </div>
                )}
              </div>
              {updateInfo.body && (
                <div className="bg-gray-50 dark:bg-ink-800/50 rounded-lg p-3 max-h-40 overflow-y-auto">
                  <p className="text-sm text-gray-700 dark:text-ink-200 whitespace-pre-wrap">{updateInfo.body}</p>
                </div>
              )}
            </>
          )}

          {isDownloading && progress && (
            <div className="space-y-2">
              <div className="w-full bg-gray-200 dark:bg-ink-800 rounded-full h-3">
                <div
                  className="bg-blue-600 h-3 rounded-full transition-all duration-300 ease-out"
                  style={{ width: `${Math.min(progress.percentage, 100)}%` }}
                />
              </div>
              <div className="flex justify-between text-xs text-gray-600 dark:text-ink-300">
                <span>{Math.round(progress.percentage)}% complete</span>
                {progress.total > 0 && <span>{formatBytes(progress.downloaded)} / {formatBytes(progress.total)}</span>}
              </div>
              <p className="text-sm text-muted-foreground text-center">
                The app will restart automatically after installation
              </p>
            </div>
          )}

          {error && (
            <div className="bg-red-50 dark:bg-red-500/10 border border-red-200 dark:border-red-500/30 rounded-lg p-3">
              <p className="text-sm text-red-800 dark:text-red-200">{error}</p>
            </div>
          )}
        </div>

        <DialogFooter>
          {!isDownloading && !error && (
            <>
              <Button variant="outline" onClick={() => handleOpenChange(false)}>Later</Button>
              <Button onClick={handleDownloadAndInstall} className="bg-blue-600 hover:bg-blue-700">
                <Download className="h-4 w-4 mr-2" />
                Download & Install
              </Button>
            </>
          )}
          {error && <Button variant="outline" onClick={() => handleOpenChange(false)}>Close</Button>}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
