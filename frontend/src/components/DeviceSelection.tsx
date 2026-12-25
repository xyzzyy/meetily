import React, { useState, useEffect } from 'react';
import { RefreshCw, Mic, Speaker, CircleHelp } from 'lucide-react';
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

interface DeviceSelectProps {
  id: string;
  icon: React.ReactNode;
  label: string;
  helpAriaLabel: string;
  helpText: string;
  placeholder: string;
  defaultLabel: string;
  emptyText: string;
  deviceType: 'Input' | 'Output';
  devices: AudioDevice[];
  allDevices: AudioDevice[];
  selectedDevice: string | null;
  disabled: boolean;
  onSelect: (optionValue: string) => void;
}

function DeviceSelect({
  id,
  icon,
  label,
  helpAriaLabel,
  helpText,
  placeholder,
  defaultLabel,
  emptyText,
  deviceType,
  devices,
  allDevices,
  selectedDevice,
  disabled,
  onSelect,
}: DeviceSelectProps) {
  return (
    <div className="space-y-2">
      <div className="flex items-center gap-2">
        {icon}
        <Label htmlFor={id} className="text-sm font-medium text-gray-700 dark:text-ink-200">
          {label}
        </Label>
        <Tooltip>
          <TooltipTrigger asChild>
            <button
              type="button"
              aria-label={helpAriaLabel}
              className="text-gray-400 dark:text-ink-500 hover:text-gray-600 dark:hover:text-ink-300 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 rounded-full"
            >
              <CircleHelp aria-hidden="true" className="h-4 w-4" />
            </button>
          </TooltipTrigger>
          <TooltipContent className="max-w-xs">{helpText}</TooltipContent>
        </Tooltip>
      </div>
      <Select
        value={encodeDeviceOption(selectedDevice)}
        onValueChange={onSelect}
        disabled={disabled}
      >
        <SelectTrigger id={id} className="w-full">
          <SelectValue placeholder={placeholder} />
        </SelectTrigger>
        <SelectContent>
          <SelectItem value={encodeDeviceOption(null)}>{defaultLabel}</SelectItem>
          {selectedDevice && !isDeviceAvailable(allDevices, deviceType, selectedDevice) && (
            <SelectItem value={encodeDeviceOption(selectedDevice)}>
              {cachedDeviceLabel(selectedDevice)} — Unavailable — choose a device
            </SelectItem>
          )}
          {devices.map((device) => (
            <SelectItem key={device.name} value={encodeDeviceOption(device.name)}>
              {deviceLabel(device)}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      {devices.length === 0 && (
        <p className="text-xs text-gray-500 dark:text-ink-400">{emptyText}</p>
      )}
    </div>
  );
}

export function DeviceSelection({ selectedDevices, onDeviceChange, disabled = false }: DeviceSelectionProps) {
  const [devices, setDevices] = useState<AudioDevice[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);

  const inputDevices = devices.filter(device => device.device_type === 'Input');
  const outputDevices = devices.filter(device => device.device_type === 'Output');

  const fetchDevices = async () => {
    try {
      setError(null);
      const result = await fetchAudioDevices();
      setDevices(result);
    } catch (err) {
      console.error('Failed to fetch audio devices:', err);
      setError('Failed to load audio devices. Please check your system audio settings.');
    } finally {
      setLoading(false);
      setRefreshing(false);
    }
  };

  useEffect(() => {
    fetchDevices();
  }, []);

  const handleRefresh = async () => {
    setRefreshing(true);
    await fetchDevices();
  };

  const handleDeviceChange = (key: keyof SelectedDevices) => (optionValue: string) => {
    const deviceName = decodeDeviceOption(optionValue);
    if (deviceName === undefined) return;
    onDeviceChange({
      ...selectedDevices,
      [key]: deviceName,
    });
  };

  if (loading) {
    return (
      <div className="p-4 space-y-4">
        <div className="animate-pulse">
          <div className="h-4 bg-gray-200 dark:bg-ink-800 rounded w-1/3 mb-4"></div>
          <div className="h-10 bg-gray-200 dark:bg-ink-800 rounded mb-3"></div>
          <div className="h-10 bg-gray-200 dark:bg-ink-800 rounded"></div>
        </div>
      </div>
    );
  }

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <h4 className="text-sm font-medium text-gray-900 dark:text-ink-100">Audio Devices</h4>
        <button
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
        <DeviceSelect
          id="mic-selection"
          icon={<Mic className="h-4 w-4 text-gray-600 dark:text-ink-300" />}
          label="Microphone"
          helpAriaLabel="About microphone selection"
          helpText="Choose a mic to record. Default follows your system’s selected microphone."
          placeholder="Select Microphone"
          defaultLabel="Default Microphone"
          emptyText="No microphone devices found"
          deviceType="Input"
          devices={inputDevices}
          allDevices={devices}
          selectedDevice={selectedDevices.micDevice}
          disabled={disabled}
          onSelect={handleDeviceChange('micDevice')}
        />

        <DeviceSelect
          id="system-selection"
          icon={<Speaker className="h-4 w-4 text-gray-600 dark:text-ink-300" />}
          label="System Audio"
          helpAriaLabel="About system audio selection"
          helpText="Choose audio to record. Default follows your system’s selected output."
          placeholder="Select System Audio"
          defaultLabel="Default System Audio"
          emptyText="No system audio devices found"
          deviceType="Output"
          devices={outputDevices}
          allDevices={devices}
          selectedDevice={selectedDevices.systemDevice}
          disabled={disabled}
          onSelect={handleDeviceChange('systemDevice')}
        />
      </div>

      <div className="text-xs text-gray-500 dark:text-ink-400 space-y-1">
        <p>• <strong>Microphone:</strong> Records your voice and ambient sound</p>
        <p>• <strong>System Audio:</strong> Records computer audio (music, calls, etc.)</p>
      </div>
    </div>
  );
}
