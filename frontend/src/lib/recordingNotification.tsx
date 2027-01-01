import { toast } from 'sonner';

/**
 * Shows the recording notification toast with compliance message.
 * Checks user preferences and displays a dismissible toast with:
 * - notice to inform participants
 * - "Don't show again" checkbox
 * - Acknowledgment button
 *
 * @returns Promise<void> - Resolves when notification is shown or skipped
 */
export async function showRecordingNotification(): Promise<void> {
  try {
    const { Store } = await import('@tauri-apps/plugin-store');
    const store = await Store.load('preferences.json');
    const showNotification = await store.get<boolean>('show_recording_notification') ?? true;

    if (showNotification) {
      let dontShowAgain = false;
      let preferenceSaved = false;

      const persistPreference = async () => {
        if (!dontShowAgain || preferenceSaved) return;
        preferenceSaved = true;
        try {
          await store.set('show_recording_notification', false);
          await store.save();
        } catch (error) {
          preferenceSaved = false;
          console.error('Failed to save recording notification preference:', error);
        }
      };

      const toastId = toast.info('🔴 Recording Started', {
        description: (
          <div className="space-y-3 min-w-[280px]">
            <p className="text-sm font-medium text-gray-900 dark:text-ink-100">
              Inform all participants this meeting is being recorded.
            </p>
            <label className="flex items-center gap-2 text-xs cursor-pointer hover:bg-blue-100 dark:hover:bg-blue-500/15 p-2 rounded transition-colors">
              <input
                type="checkbox"
                onChange={(e) => {
                  dontShowAgain = e.target.checked;
                }}
                className="rounded border-gray-300 dark:border-ink-700 text-blue-600 dark:text-blue-400 focus:ring-blue-500 focus:ring-2"
              />
              <span className="select-none text-gray-700 dark:text-ink-200">Don't show this again</span>
            </label>
            <button
              onClick={async () => {
                await persistPreference();
                toast.dismiss(toastId);
              }}
              className="w-full px-3 py-1.5 bg-primary text-primary-foreground text-xs rounded hover:bg-primary/90 transition-colors font-medium"
            >
              I've Notified Participants
            </button>
          </div>
        ),
        duration: 10000,
        position: 'bottom-right',
        onDismiss: () => { void persistPreference(); },
        onAutoClose: () => { void persistPreference(); },
      });
    }
  } catch (notificationError) {
    console.error('Failed to show recording notification:', notificationError);
    // Don't fail the recording if notification fails
  }
}
