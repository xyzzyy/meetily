import React, { useState, useEffect } from 'react';
import { RefreshCw, Mic, Speaker, CircleHelp } from 'lucide-react';
import { AudioBackendSelector } from './AudioBackendSelector';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { Label } from '@/components/ui/label';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import {
  AudioDevice,
  SelectedDevices,
  decodeDeviceOption,
  deviceLabel,
  encodeDeviceOption,
  fetchAudioDevices,
  isDeviceAvailable,
  cachedDeviceLabel,
} from '@/lib/audioDevices';

export type { AudioDevice, SelectedDevices };

interface DeviceSelectionProps {
  selectedDevices: SelectedDevices;
  onDeviceChange: (devices: SelectedDevices) => void;
  disabled?: boolean;
}

export function DeviceSelection({ selectedDevices, onDeviceChange, disabled = false }: DeviceSelectionProps) {
  const [devices, setDevices] = useState<AudioDevice[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);

  const inputDevices = devices.filter(d => d.device_type === 'Input');
  const outputDevices = devices.filter(d => d.device_type === 'Output');

  // Fetch available audio devices
  const fetchDevices = async () => {
    try {
      setError(null);
      setDevices(await fetchAudioDevices());
    } catch (err) {
      console.error('Failed to fetch audio devices:', err);
      setError('Failed to load audio devices. Please check your system audio settings.');
    } finally {
      setLoading(false);
      setRefreshing(false);
    }
  };

  useEffect(() => { void fetchDevices(); }, []);

  // Handle device refresh
  const handleRefresh = async () => {
    setRefreshing(true);
    await fetchDevices();
  };

  // Handle microphone device selection
  const handleDeviceChange = (field: 'micDevice' | 'systemDevice', optionValue: string) => {
    const deviceName = decodeDeviceOption(optionValue);
    if (deviceName === undefined) return;
    onDeviceChange({ ...selectedDevices, [field]: deviceName });
  };

  if (loading) {
    return (
      <div className="p-4 space-y-4">
        <div className="animate-pulse">
          <div className="h-4 bg-gray-200 dark:bg-ink-800 rounded w-1/3 mb-4" />
          <div className="h-10 bg-gray-200 dark:bg-ink-800 rounded mb-3" />
          <div className="h-10 bg-gray-200 dark:bg-ink-800 rounded" />
        </div>
      </div>
    );
  }

  const renderSelect = (opts: {
    id: string;
    label: string;
    icon: React.ReactNode;
    ariaLabel: string;
    tooltip: string;
    placeholder: string;
    defaultLabel: string;
    emptyText: string;
    deviceType: 'Input' | 'Output';
    list: AudioDevice[];
    selected: string | null;
    field: 'micDevice' | 'systemDevice';
  }) => (
    <div className="space-y-2">
      <div className="flex items-center gap-2">
        {opts.icon}
        <Label htmlFor={opts.id} className="text-sm font-medium text-gray-700 dark:text-ink-200">{opts.label}</Label>
        <Tooltip>
          <TooltipTrigger asChild>
            <button
              type="button"
              aria-label={opts.ariaLabel}
              className="text-gray-400 dark:text-ink-500 hover:text-gray-600 dark:hover:text-ink-300 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 rounded-full"
            >
              <CircleHelp aria-hidden="true" className="h-4 w-4" />
            </button>
          </TooltipTrigger>
          <TooltipContent className="max-w-xs">{opts.tooltip}</TooltipContent>
        </Tooltip>
      </div>
      <Select
        value={encodeDeviceOption(opts.selected)}
        onValueChange={val => handleDeviceChange(opts.field, val)}
        disabled={disabled}
      >
        <SelectTrigger id={opts.id} className="w-full">
          <SelectValue placeholder={opts.placeholder} />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={encodeDeviceOption(null)}>{opts.defaultLabel}</SelectItem>
          {opts.selected && !isDeviceAvailable(devices, opts.deviceType, opts.selected) && (
            <SelectItem value={encodeDeviceOption(opts.selected)}>
              {cachedDeviceLabel(opts.selected)} — Unavailable — choose a device
            </SelectItem>
          )}
          {opts.list.map(device => (
            <SelectItem key={device.name} value={encodeDeviceOption(device.name)}>
              {deviceLabel(device)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      {opts.list.length === 0 && <p className="text-xs text-gray-500 dark:text-ink-400">{opts.emptyText}</p>}
    </div>
  );

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <h4 className="text-sm font-medium text-gray-900 dark:text-ink-100">Audio Devices</h4>
        <button
          type="button"
          aria-label="Refresh audio devices"
          onClick={handleRefresh}
          disabled={refreshing || disabled}
          className="h-8 w-8 p-0 inline-flex items-center justify-center rounded-md text-sm font-medium transition-colors hover:bg-gray-100 dark:hover:bg-ink-800 disabled:pointer-events-none disabled:opacity-50"
        >
          <RefreshCw className={`h-4 w-4 ${refreshing ? 'animate-spin' : ''}`} />
        </button>
      </div>

      {error && (
        <div className="p-3 text-sm text-red-700 dark:text-red-300 bg-red-50 dark:bg-red-500/10 border border-red-200 dark:border-red-500/30 rounded-md">
          {error}
        </div>
      )}

      <div className="space-y-3">
        {renderSelect({
          id: 'mic-selection',
          label: 'Microphone',
          icon: <Mic className="h-4 w-4 text-gray-600 dark:text-ink-300" />,
          ariaLabel: 'About microphone selection',
          tooltip: 'Choose a mic to record. Default follows your system’s selected microphone.',
          placeholder: 'Select Microphone',
          defaultLabel: 'Default Microphone',
          emptyText: 'No microphone devices found',
          deviceType: 'Input',
          list: inputDevices,
          selected: selectedDevices.micDevice,
          field: 'micDevice',
        })}
        {renderSelect({
          id: 'system-selection',
          label: 'System Audio',
          icon: <Speaker className="h-4 w-4 text-gray-600 dark:text-ink-300" />,
          ariaLabel: 'About system audio selection',
          tooltip: 'Choose audio to record. Default follows your system’s selected output.',
          placeholder: 'Select System Audio',
          defaultLabel: 'Default System Audio',
          emptyText: 'No system audio devices found',
          deviceType: 'Output',
          list: outputDevices,
          selected: selectedDevices.systemDevice,
          field: 'systemDevice',
        })}
        {!disabled && (
          <div className="pt-3 border-t border-gray-100 dark:border-ink-800">
            <AudioBackendSelector disabled={disabled} />
          </div>
        )}
      </div>

      <div className="text-xs text-gray-500 dark:text-ink-400 space-y-1">
        <p>• <strong>Microphone:</strong> Records your voice and ambient sound</p>
        <p>• <strong>System Audio:</strong> Records computer audio (music, calls, etc.)</p>
      </div>
    </div>
  );
}
