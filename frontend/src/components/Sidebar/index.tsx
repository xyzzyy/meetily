'use client';

import React, { Suspense, useState, useMemo, useEffect, useCallback, useRef } from 'react';
import {
  File, Settings, ChevronLeftCircle, ChevronRightCircle, Home, Trash2,
  Mic, Square, Plus, Pencil, NotebookPen, SearchIcon, X, Upload,
} from 'lucide-react';
import { useRouter, usePathname, useSearchParams } from 'next/navigation';
import { useSidebar } from './SidebarProvider';
import type { CurrentMeeting } from '@/components/Sidebar/SidebarProvider';
import { ConfirmationModal } from '../ConfirmationModel/confirmation-modal';
import { invoke } from '@tauri-apps/api/core';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { toast } from 'sonner';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import { useImportDialog } from '@/contexts/ImportDialogContext';
import { useConfig } from '@/contexts/ConfigContext';
import { Dialog, DialogContent, DialogFooter, DialogTitle } from '@/components/ui/dialog';
import { VisuallyHidden } from '@/components/ui/visually-hidden';
import Logo from '../Logo';
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from '../ui/input-group';

function IconTooltipButton({
  label, onClick, disabled, className, children,
}: {
  label: string; onClick: () => void; disabled?: boolean; className: string; children: React.ReactNode;
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button type="button" aria-label={label} onClick={onClick} disabled={disabled} className={className}>{children}</button>
      </TooltipTrigger>
      <TooltipContent side="right"><p>{label}</p></TooltipContent>
    </Tooltip>
  );
}

const SidebarContent: React.FC = () => {
  const router = useRouter();
  const pathname = usePathname();
  const searchParams = useSearchParams();
  const routeMeetingId = searchParams?.get('id');
  const sidebarToggleRef = useRef<HTMLButtonElement>(null);
  const editTriggerRef = useRef<HTMLElement | null>(null);
  const {
    currentMeeting, setCurrentMeeting, isCollapsed, doodlePath, doodleDate,
    toggleCollapse, handleRecordingToggle, searchTranscripts, searchResults,
    isSearching, meetings, setMeetings,
  } = useSidebar();
  const { isRecording } = useRecordingState();
  const { openImportDialog } = useImportDialog();
  const { betaFeatures } = useConfig();

  const [searchQuery, setSearchQuery] = useState('');
  const searchDebounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [editModal, setEditModal] = useState<{ meetingId: string | null; title: string }>({ meetingId: null, title: '' });
  const [deleteItemId, setDeleteItemId] = useState<string | null>(null);

  useEffect(() => () => { if (searchDebounceRef.current) clearTimeout(searchDebounceRef.current); }, []);
  useEffect(() => {
    (window as any).openSettings = () => router.push('/settings');
    return () => { delete (window as any).openSettings; };
  }, [router]);

  const openSettingsRoute = () => router.push('/settings');

  const handleSearchChange = useCallback((value: string) => {
    setSearchQuery(value);
    if (searchDebounceRef.current) {
      clearTimeout(searchDebounceRef.current);
      searchDebounceRef.current = null;
    }
    if (!value.trim()) return;
    searchDebounceRef.current = setTimeout(() => { void searchTranscripts(value); }, 200);
  }, [searchTranscripts]);

  const handleDelete = async (itemId: string) => {
    try {
      await invoke('api_delete_meeting', { meetingId: itemId });
      setMeetings(meetings.filter((m: CurrentMeeting) => m.id !== itemId));
      toast.success('Meeting deleted successfully', { description: 'All associated data has been removed' });
      if (currentMeeting?.id === itemId) {
        setCurrentMeeting({ id: 'intro-call', title: '+ New Call' });
        router.push('/');
      }
    } catch (error) {
      toast.error('Failed to delete meeting', { description: error instanceof Error ? error.message : String(error) });
    }
  };

  const handleEditConfirm = async () => {
    const newTitle = editModal.title.trim();
    if (!editModal.meetingId) return;
    if (!newTitle) { toast.error('Meeting title cannot be empty'); return; }
    try {
      await invoke('api_save_meeting_title', { meetingId: editModal.meetingId, title: newTitle });
      setMeetings(meetings.map((m: CurrentMeeting) => (m.id === editModal.meetingId ? { ...m, title: newTitle } : m)));
      if (currentMeeting?.id === editModal.meetingId) setCurrentMeeting({ id: editModal.meetingId, title: newTitle });
      toast.success('Meeting title updated successfully');
      setEditModal({ meetingId: null, title: '' });
    } catch (error) {
      toast.error('Failed to update meeting title', { description: error instanceof Error ? error.message : String(error) });
    }
  };

  const searchResultsById = useMemo(() => {
    const map = new Map<string, (typeof searchResults)[number]>();
    for (const r of searchResults) if (!map.has(r.id)) map.set(r.id, r);
    return map;
  }, [searchResults]);

  const visibleMeetings = useMemo(() => {
    if (!searchQuery.trim()) return meetings;
    const query = searchQuery.toLowerCase();
    return meetings.filter(({ id, title }) => searchResultsById.has(id) || title.toLowerCase().includes(query));
  }, [meetings, searchQuery, searchResultsById]);

  const navBtn = (active: boolean) =>
    `p-2 rounded-lg transition-colors duration-150 ${active ? 'bg-gray-100 dark:bg-ink-800' : 'hover:bg-gray-100 dark:hover:bg-ink-800'}`;

  return (
    <div className="fixed top-0 left-0 h-screen z-40">
      <button
        ref={sidebarToggleRef}
        type="button"
        onClick={toggleCollapse}
        aria-label={isCollapsed ? 'Expand sidebar' : 'Collapse sidebar'}
        aria-expanded={!isCollapsed}
        className="absolute -right-4 top-20 z-50 p-1 bg-white dark:bg-ink-900 hover:bg-gray-100 dark:hover:bg-ink-800 rounded-full shadow-lg border"
      >
        {isCollapsed ? <ChevronRightCircle className="w-6 h-6" /> : <ChevronLeftCircle className="w-6 h-6" />}
      </button>

      <div className={`h-screen bg-white dark:bg-ink-900 border-r shadow-sm flex flex-col transition-all duration-300 ${isCollapsed ? 'w-16' : 'w-64'}`}>
        <div className="flex-shrink-0 h-22 flex items-center">
          <div className="flex-1">
            {!isCollapsed && (
              <div className="p-3">
                <Logo isCollapsed={isCollapsed} />
                <div className="relative mb-1">
                  <InputGroup>
                    <InputGroupInput placeholder="Search meeting content..." value={searchQuery} onChange={e => handleSearchChange(e.target.value)} />
                    <InputGroupAddon><SearchIcon /></InputGroupAddon>
                    {searchQuery && (
                      <InputGroupAddon align="inline-end">
                        <InputGroupButton aria-label="Clear search" onClick={() => handleSearchChange('')}><X /></InputGroupButton>
                      </InputGroupAddon>
                    )}
                  </InputGroup>
                </div>
              </div>
            )}
          </div>
        </div>

        <div className="flex-1 flex flex-col min-h-0">
          {!isCollapsed && (
            <div className="flex-shrink-0 flex">
              <button
                type="button"
                onClick={() => router.push('/')}
                className="p-3 text-lg font-semibold items-center hover:bg-gray-100 dark:hover:bg-ink-800 h-10 flex flex-1 mx-3 mt-3 rounded-lg cursor-pointer"
              >
                <Home className="w-4 h-4 mr-2" />
                <span>Home</span>
              </button>
            </div>
          )}

          <div className="flex-1 flex flex-col min-h-0">
            {isCollapsed ? (
              <TooltipProvider>
                <div className="flex flex-col items-center space-y-4 mt-4">
                  <Logo isCollapsed={isCollapsed} doodlePath={doodlePath} doodleDate={doodleDate} />
                  <IconTooltipButton label="Home" onClick={() => router.push('/')} className={navBtn(pathname === '/')}>
                    <Home className="w-5 h-5 text-gray-600 dark:text-ink-300" />
                  </IconTooltipButton>
                  <IconTooltipButton
                    label={isRecording ? 'Recording in progress...' : 'Start Recording'}
                    onClick={handleRecordingToggle}
                    disabled={isRecording}
                    className={`p-2 ${isRecording ? 'bg-red-500 cursor-not-allowed' : 'bg-red-500 hover:bg-red-600'} rounded-full transition-colors duration-150 shadow-sm`}
                  >
                    {isRecording ? <Square className="w-5 h-5 text-white" /> : <Mic className="w-5 h-5 text-white" />}
                  </IconTooltipButton>
                  {betaFeatures.importAndRetranscribe && (
                    <IconTooltipButton label="Import Audio" onClick={() => openImportDialog()} className="p-2 rounded-lg transition-colors duration-150 hover:bg-blue-100 dark:hover:bg-blue-500/15 bg-blue-50 dark:bg-blue-500/10">
                      <Upload className="w-5 h-5 text-blue-600 dark:text-blue-400" />
                    </IconTooltipButton>
                  )}
                  <IconTooltipButton label="Meeting Notes" onClick={toggleCollapse} className={navBtn(Boolean(pathname?.includes('/meeting-details')))}>
                    <NotebookPen className="w-5 h-5 text-gray-600 dark:text-ink-300" />
                  </IconTooltipButton>
                  <IconTooltipButton label="Settings" onClick={openSettingsRoute} className={navBtn(pathname === '/settings')}>
                    <Settings className="w-5 h-5 text-gray-600 dark:text-ink-300" />
                  </IconTooltipButton>
                </div>
              </TooltipProvider>
            ) : (
              <>
                <div className="flex flex-shrink-0 items-center p-3 text-lg font-semibold h-10 mx-3 mt-3 rounded-lg">
                  <NotebookPen className="w-4 h-4 mr-2 text-gray-600 dark:text-ink-300" />
                  <span className="text-gray-700 dark:text-ink-200">Meeting Notes</span>
                  {searchQuery && isSearching && <span className="ml-2 text-xs text-blue-500 dark:text-blue-400 animate-pulse">Searching...</span>}
                </div>
                <div className="flex-1 overflow-y-auto custom-scrollbar min-h-0">
                  <div className="mx-3">
                    {visibleMeetings.map(item => {
                      const isActive = currentMeeting?.id === item.id;
                      const isMeetingItem = item.id.includes('-') && !item.id.startsWith('intro-call');
                      const isCurrentRoute = item.id.startsWith('intro-call')
                        ? pathname === '/'
                        : isMeetingItem
                          ? pathname === '/meeting-details' && routeMeetingId === item.id
                          : pathname === `/notes/${encodeURIComponent(item.id)}`;
                      const matchingResult = isMeetingItem && searchQuery.trim() ? searchResultsById.get(item.id) : undefined;
                      const highlight = isActive
                        ? 'bg-blue-100 dark:bg-blue-500/15 text-blue-700 dark:text-blue-300'
                        : matchingResult ? 'bg-yellow-50 dark:bg-yellow-500/10' : 'hover:bg-gray-50 dark:hover:bg-ink-800';
                      return (
                        <div
                          key={item.id}
                          className={`relative flex items-center transition-all duration-150 group pl-6 pr-3 py-2 my-0.5 rounded-md text-sm cursor-pointer ${highlight}`}
                        >
                          <div className="flex flex-col w-full">
                            <div className="flex items-center w-full">
                              {/* The after: layer keeps the whole row clickable. */}
                              <button
                                type="button"
                                className="flex flex-1 min-w-0 items-center text-left rounded after:absolute after:inset-0 after:rounded-md after:content-[''] focus-visible:outline focus-visible:outline-2 focus-visible:outline-blue-500"
                                aria-current={isActive && isCurrentRoute ? 'page' : undefined}
                                onClick={() => {
                                  setCurrentMeeting({ id: item.id, title: item.title });
                                  router.push(item.id.startsWith('intro-call') ? '/' : item.id.includes('-')
                                    ? `/meeting-details?id=${encodeURIComponent(item.id)}` : `/notes/${encodeURIComponent(item.id)}`);
                                }}
                              >
                                <span className={`flex-shrink-0 flex items-center justify-center w-6 h-6 rounded-full mr-2 ${isMeetingItem ? 'bg-gray-100 dark:bg-ink-800' : 'bg-blue-100 dark:bg-blue-500/15'}`}>
                                  {isMeetingItem ? <File className="w-3.5 h-3.5 text-gray-600 dark:text-ink-300" /> : <Plus className="w-3.5 h-3.5 text-blue-600 dark:text-blue-400" />}
                                </span>
                                <span className="flex-1 break-words">{item.title}</span>
                              </button>
                              {isMeetingItem && (
                                <div className="relative z-10 flex items-center gap-1 opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 transition-opacity duration-150">
                                  <button
                                    onClick={e => { e.stopPropagation(); editTriggerRef.current = e.currentTarget; setEditModal({ meetingId: item.id, title: item.title }); }}
                                    className="hover:text-blue-600 dark:hover:text-blue-400 p-1 rounded-md hover:bg-blue-50 dark:hover:bg-blue-500/10 flex-shrink-0"
                                    aria-label="Edit meeting title"
                                  >
                                    <Pencil className="w-4 h-4" />
                                  </button>
                                  <button
                                    onClick={e => { e.stopPropagation(); setDeleteItemId(item.id); }}
                                    className="hover:text-red-600 dark:hover:text-red-400 p-1 rounded-md hover:bg-red-50 dark:hover:bg-red-500/10 flex-shrink-0"
                                    aria-label="Delete meeting"
                                  >
                                    <Trash2 className="w-4 h-4" />
                                  </button>
                                </div>
                              )}
                            </div>
                            {matchingResult && (
                              <div className="mt-1 ml-8 text-xs text-gray-500 dark:text-ink-400 bg-yellow-50 dark:bg-yellow-500/10 p-1.5 rounded border border-yellow-100 dark:border-yellow-500/30 line-clamp-2">
                                <span className="font-medium text-yellow-600 dark:text-yellow-400">Match:</span> {matchingResult.matchContext}
                              </div>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </div>
              </>
            )}
          </div>
        </div>

        {!isCollapsed && (
          <div className="flex-shrink-0 p-2 border-t border-gray-100 dark:border-ink-800">
            <button
              onClick={handleRecordingToggle}
              disabled={isRecording}
              className={`w-full flex items-center justify-center px-3 py-2 text-sm font-medium ${isRecording ? 'bg-red-100 text-red-700 dark:bg-red-500/15 dark:text-red-300 cursor-not-allowed' : 'bg-red-500 hover:bg-red-600 text-white'} rounded-lg transition-colors shadow-sm`}
            >
              {isRecording ? <><Square className="w-4 h-4 mr-2" /><span>Recording in progress...</span></> : <><Mic className="w-4 h-4 mr-2" /><span>Start Recording</span></>}
            </button>
            {betaFeatures.importAndRetranscribe && (
              <button
                onClick={() => openImportDialog()}
                className="w-full flex items-center justify-center px-3 py-2 mt-1 text-sm font-medium text-gray-700 dark:text-ink-200 bg-blue-100 dark:bg-blue-500/15 hover:bg-blue-200 dark:hover:bg-blue-500/20 rounded-lg transition-colors shadow-sm"
              >
                <Upload className="w-4 h-4 mr-2" />
                <span>Import Audio</span>
              </button>
            )}
            <button
              onClick={() => router.push('/settings')}
              className="w-full flex items-center justify-center px-3 py-1.5 mt-1 mb-1 text-sm font-medium text-gray-700 dark:text-ink-200 bg-gray-200 dark:bg-ink-800 hover:bg-gray-300 dark:hover:bg-ink-700 rounded-lg transition-colors shadow-sm"
            >
              <Settings className="w-4 h-4 mr-2" />
              <span>Settings</span>
            </button>
            <div className="w-full flex items-center justify-center px-3 py-1 text-xs text-gray-400">v0.5.0</div>
          </div>
        )}
      </div>

      <ConfirmationModal
        returnFocusRef={sidebarToggleRef}
        isOpen={deleteItemId !== null}
        text="Are you sure you want to delete this meeting? This action cannot be undone."
        onConfirm={() => { if (deleteItemId) void handleDelete(deleteItemId); setDeleteItemId(null); }}
        onCancel={() => setDeleteItemId(null)}
      />

      <Dialog open={editModal.meetingId !== null} onOpenChange={open => { if (!open) setEditModal({ meetingId: null, title: '' }); }}>
        <DialogContent className="sm:max-w-[425px]" onCloseAutoFocus={event => {
          event.preventDefault();
          (editTriggerRef.current?.isConnected ? editTriggerRef.current : sidebarToggleRef.current)?.focus();
        }}>
          <VisuallyHidden><DialogTitle>Edit Meeting Title</DialogTitle></VisuallyHidden>
          <div className="py-4">
            <h3 className="text-lg font-semibold mb-4">Edit Meeting Title</h3>
            <label htmlFor="meeting-title" className="block text-sm font-medium text-gray-700 dark:text-ink-200 mb-2">Meeting Title</label>
            <input
              id="meeting-title"
              type="text"
              value={editModal.title}
              onChange={e => setEditModal(prev => ({ ...prev, title: e.target.value }))}
              onKeyDown={e => {
                if (e.key === 'Enter') void handleEditConfirm();
                else if (e.key === 'Escape') setEditModal({ meetingId: null, title: '' });
              }}
              className="w-full px-3 py-2 border border-gray-300 dark:border-ink-700 rounded-md focus:outline-none focus:ring-2 focus:ring-blue-500 focus:border-transparent"
              placeholder="Enter meeting title"
              autoFocus
            />
          </div>
          <DialogFooter>
            <button onClick={() => setEditModal({ meetingId: null, title: '' })} className="px-4 py-2 text-sm font-medium text-gray-700 dark:text-ink-200 bg-gray-100 dark:bg-ink-800 hover:bg-gray-200 dark:hover:bg-ink-700 rounded-md transition-colors">
              Cancel
            </button>
            <button onClick={handleEditConfirm} className="px-4 py-2 text-sm font-medium text-white bg-blue-600 hover:bg-blue-700 rounded-md transition-colors">
              Save
            </button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
};

const Sidebar: React.FC = () => (
  <Suspense fallback={null}>
    <SidebarContent />
  </Suspense>
);

export default Sidebar;
