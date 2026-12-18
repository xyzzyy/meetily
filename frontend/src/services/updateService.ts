import type { Update } from '@tauri-apps/plugin-updater';
import { relaunch } from '@tauri-apps/plugin-process';
import { getVersion } from '@tauri-apps/api/app';

export interface UpdateInfo {
  available: boolean;
  currentVersion: string;
  version?: string;
  date?: string;
  body?: string;
  downloadUrl?: string;
}

export interface UpdateProgress {
  downloaded: number;
  total: number;
  percentage: number;
}

export class UpdateService {
  async checkForUpdates(_force = false): Promise<UpdateInfo> {
    return { available: false, currentVersion: await getVersion() };
  }

  async downloadAndInstall(update: Update, onProgress?: (progress: UpdateProgress) => void): Promise<void> {
    await update.download();
    onProgress?.({ downloaded: 100, total: 100, percentage: 100 });
    await update.install();
    await relaunch();
  }

  getCurrentVersion = () => getVersion();
  wasCheckedRecently = () => false;
}

export const updateService = new UpdateService();
