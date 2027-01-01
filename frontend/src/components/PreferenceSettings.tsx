"use client"

import { useEffect, useState } from "react"
import { Switch } from "./ui/switch"
import { FolderOpen } from "lucide-react"
import { invoke } from "@tauri-apps/api/core"
import { toast } from "sonner"
import { useConfig, NotificationSettings } from "@/contexts/ConfigContext"
import { ThemeSettings } from './ThemeSettings'

export function PreferenceSettings() {
  const {
    notificationSettings,
    storageLocations,
    isLoadingPreferences,
    loadPreferences,
    updateNotificationSettings
  } = useConfig();

  const [isSavingNotifications, setIsSavingNotifications] = useState(false);

  useEffect(() => {
    loadPreferences();
  }, [loadPreferences]);

  const notificationsEnabled = notificationSettings
    ? notificationSettings.notification_preferences.show_recording_started &&
      notificationSettings.notification_preferences.show_recording_stopped
    : null;

  const handleNotificationsToggle = async (enabled: boolean) => {
    if (!notificationSettings) {
      toast.error('Notification settings are unavailable. Please restart the app and try again.');
      return;
    }

    setIsSavingNotifications(true);
    try {
      const updatedSettings: NotificationSettings = {
        ...notificationSettings,
        notification_preferences: {
          ...notificationSettings.notification_preferences,
          show_recording_started: enabled,
          show_recording_stopped: enabled,
        }
      };
      await updateNotificationSettings(updatedSettings);
    } catch (error) {
      console.error('Failed to update notification settings:', error);
      toast.error('Failed to save notification settings');
    } finally {
      setIsSavingNotifications(false);
    }
  };

  const handleOpenFolder = async (folderType: 'database' | 'models' | 'recordings') => {
    try {
      switch (folderType) {
        case 'database':
          await invoke('open_database_folder');
          break;
        case 'models':
          await invoke('open_models_folder');
          break;
        case 'recordings':
          await invoke('open_recordings_folder');
          break;
      }
    } catch (error) {
      console.error(`Failed to open ${folderType} folder:`, error);
    }
  };

  // Show loading only if we're actually loading and don't have cached data
  if (isLoadingPreferences && !notificationSettings && !storageLocations) {
    return <div className="max-w-2xl mx-auto p-6">Loading Preferences...</div>
  }

  return (
    <div className="space-y-6">
      <ThemeSettings />
      {/* Notifications Section */}
      <div className="bg-white dark:bg-ink-900 rounded-lg border border-gray-200 dark:border-ink-800 p-6 shadow-sm">
        <div className="flex items-center justify-between">
          <div>
            <h3 className="text-lg font-semibold text-gray-900 dark:text-ink-100 mb-2">Notifications</h3>
            <p className="text-sm text-gray-600 dark:text-ink-300">Enable or disable notifications of start and end of meeting</p>
          </div>
          <Switch
            checked={notificationsEnabled ?? false}
            disabled={isSavingNotifications || !notificationSettings}
            onCheckedChange={handleNotificationsToggle}
          />
        </div>
        {!isLoadingPreferences && !notificationSettings && (
          <p className="text-xs text-amber-600 dark:text-amber-400 mt-2">
            Could not load notification settings.
          </p>
        )}
      </div>

      {/* Data Storage Locations Section */}
      <div className="bg-white dark:bg-ink-900 rounded-lg border border-gray-200 dark:border-ink-800 p-6 shadow-sm">
        <h3 className="text-lg font-semibold text-gray-900 dark:text-ink-100 mb-4">Data Storage Locations</h3>
        <p className="text-sm text-gray-600 dark:text-ink-300 mb-6">
          View and access where Meetily stores your data
        </p>

        <div className="space-y-4">
          {/* Database Location */}
          {/* <div className="p-4 border rounded-lg bg-gray-50">
            <div className="font-medium mb-2">Database</div>
            <div className="text-sm text-gray-600 mb-3 break-all font-mono text-xs">
              {storageLocations?.database || 'Loading...'}
            </div>
            <button
              onClick={() => handleOpenFolder('database')}
              className="flex items-center gap-2 px-3 py-2 text-sm border border-gray-300 rounded-md hover:bg-gray-100 transition-colors"
            >
              <FolderOpen className="w-4 h-4" />
              Open Folder
            </button>
          </div> */}

          {/* Models Location */}
          {/* <div className="p-4 border rounded-lg bg-gray-50">
            <div className="font-medium mb-2">Whisper Models</div>
            <div className="text-sm text-gray-600 mb-3 break-all font-mono text-xs">
              {storageLocations?.models || 'Loading...'}
            </div>
            <button
              onClick={() => handleOpenFolder('models')}
              className="flex items-center gap-2 px-3 py-2 text-sm border border-gray-300 rounded-md hover:bg-gray-100 transition-colors"
            >
              <FolderOpen className="w-4 h-4" />
              Open Folder
            </button>
          </div> */}

          {/* Recordings Location */}
          <div className="p-4 border rounded-lg bg-gray-50 dark:bg-ink-800/50">
            <div className="font-medium mb-2">Meeting Recordings</div>
            <div className="text-sm text-gray-600 dark:text-ink-300 mb-3 break-all font-mono text-xs">
              {storageLocations?.recordings || 'Loading...'}
            </div>
            <button
              onClick={() => handleOpenFolder('recordings')}
              className="flex items-center gap-2 px-3 py-2 text-sm border border-gray-300 dark:border-ink-700 rounded-md hover:bg-gray-100 dark:hover:bg-ink-800 transition-colors"
            >
              <FolderOpen className="w-4 h-4" />
              Open Folder
            </button>
          </div>
        </div>

        <div className="mt-4 p-3 bg-blue-50 dark:bg-blue-500/10 rounded-md">
          <p className="text-xs text-blue-800 dark:text-blue-200">
            <strong>Note:</strong> Database and models are stored together in your application data directory for unified management.
          </p>
        </div>
      </div>
    </div>
  )
}
