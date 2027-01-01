import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

/**
 * Resolves when commands can use the database. On first launch the app creates
 * it after the window loads, and a command that needs it fails before then.
 *
 * If the check itself fails, this resolves too, so the caller's own command
 * reports the error.
 */
export async function whenDatabaseReady(): Promise<void> {
  try {
    const isReady = async () => await invoke<boolean>('is_database_ready') !== false;
    if (await isReady()) return;

    let initialized!: () => void;
    const event = new Promise<void>(resolve => { initialized = resolve; });
    // Ask again after listening, so initialization cannot finish unseen.
    const unlisten = await listen('database-initialized', () => initialized());
    try {
      if (!await isReady()) await event;
    } finally {
      unlisten();
    }
  } catch (error) {
    console.error('Failed to wait for the database:', error);
  }
}
