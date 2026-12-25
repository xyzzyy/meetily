'use client';

import React, { useState, useMemo, useEffect, useCallback, useRef } from 'react';
import { File, Settings, ChevronLeftCircle, ChevronRightCircle, Home, Trash2, Mic, Square, Pencil, NotebookPen, SearchIcon, X, Upload } from 'lucide-react';
import { useRouter, usePathname } from 'next/navigation';
import { getVersion } from '@tauri-apps/api/app';
import { useSidebar } from './SidebarProvider';
import type { CurrentMeeting } from '@/components/Sidebar/SidebarProvider';
import { ConfirmationModal } from '../ConfirmationModel/confirmation-modal';
import { invoke } from '@tauri-apps/api/core';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { toast } from 'sonner';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import { useImportDialog } from '@/contexts/ImportDialogContext';
import { useConfig } from '@/contexts/ConfigContext';

import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogTitle,
} from "@/components/ui/dialog"

import Logo from '../Logo';
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from '../ui/input-group';

const Sidebar: React.FC = () => {
  const router = useRouter();
  const pathname = usePathname();
  const {
    currentMeeting,
    setCurrentMeeting,
    isCollapsed,
    doodlePath,
    doodleDate,
    toggleCollapse,
    handleRecordingToggle,
    searchTranscripts,
    searchResults,
    isSearching,
    meetings,
    setMeetings,
  } = useSidebar();

  const { isRecording } = useRecordingState();
  const { openImportDialog } = useImportDialog();
  const { betaFeatures } = useConfig();
  const [searchQuery, setSearchQuery] = useState<string>('');
  const [appVersion, setAppVersion] = useState<string>('');
  const searchTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const [editModalState, setEditModalState] = useState<{ isOpen: boolean; meetingId: string | null; currentTitle: string }>({
    isOpen: false,
    meetingId: null,
    currentTitle: ''
  });
  const [editingTitle, setEditingTitle] = useState<string>('');
  const [deleteModalState, setDeleteModalState] = useState<{ isOpen: boolean; itemId: string | null }>({ isOpen: false, itemId: null });

  useEffect(() => {
    getVersion().then(setAppVersion).catch((err) => {
      console.error('Failed to get app version:', err);
    });
  }, []);

  useEffect(() => {
    return () => {
      if (searchTimerRef.current) clearTimeout(searchTimerRef.current);
    };
  }, []);

  const handleSearchChange = useCallback((value: string) => {
    setSearchQuery(value);

    if (searchTimerRef.current) {
      clearTimeout(searchTimerRef.current);
      searchTimerRef.current = null;
    }

    if (!value.trim()) {
      void searchTranscripts('');
      return;
    }

    searchTimerRef.current = setTimeout(() => {
      void searchTranscripts(value);
    }, 200);
  }, [searchTranscripts]);

  const filteredMeetings = useMemo(() => {
    const query = searchQuery.trim().toLowerCase();
    if (!query) return meetings;

    const matchedMeetingIds = new Set(searchResults.map(result => result.id));
    return meetings.filter(meeting =>
      matchedMeetingIds.has(meeting.id) || meeting.title.toLowerCase().includes(query)
    );
  }, [meetings, searchQuery, searchResults]);

  const handleDelete = async (itemId: string) => {
    try {
      await invoke('api_delete_meeting', {
        meetingId: itemId,
      });
      setMeetings(meetings.filter((m: CurrentMeeting) => m.id !== itemId));

      toast.success("Meeting deleted successfully", {
        description: "All associated data has been removed"
      });

      if (currentMeeting?.id === itemId) {
        setCurrentMeeting({ id: 'intro-call', title: '+ New Call' });
        router.push('/');
      }
    } catch (error) {
      console.error('Failed to delete meeting:', error);
      toast.error("Failed to delete meeting", {
        description: error instanceof Error ? error.message : String(error)
      });
    }
  };

  const handleDeleteConfirm = () => {
    if (deleteModalState.itemId) {
      handleDelete(deleteModalState.itemId);
    }
    setDeleteModalState({ isOpen: false, itemId: null });
  };

  const handleEditStart = (meetingId: string, currentTitle: string) => {
    setEditModalState({
      isOpen: true,
      meetingId,
      currentTitle
    });
    setEditingTitle(currentTitle);
  };

  const handleEditConfirm = async () => {
    const newTitle = editingTitle.trim();
    const meetingId = editModalState.meetingId;

    if (!meetingId) return;

    if (!newTitle) {
      toast.error("Meeting title cannot be empty");
      return;
    }

    try {
      await invoke('api_save_meeting_title', {
        meetingId,
        title: newTitle,
      });

      setMeetings(meetings.map((m: CurrentMeeting) =>
        m.id === meetingId ? { ...m, title: newTitle } : m
      ));

      if (currentMeeting?.id === meetingId) {
        setCurrentMeeting({ id: meetingId, title: newTitle });
      }

      toast.success("Meeting title updated successfully");
      setEditModalState({ isOpen: false, meetingId: null, currentTitle: '' });
      setEditingTitle('');
    } catch (error) {
      console.error('Failed to update meeting title:', error);
      toast.error("Failed to update meeting title", {
        description: error instanceof Error ? error.message : String(error)
      });
    }
  };

  const handleEditCancel = () => {
    setEditModalState({ isOpen: false, meetingId: null, currentTitle: '' });
    setEditingTitle('');
  };

  const renderCollapsedIcons = () => {
    if (!isCollapsed) return null;

    const isHomePage = pathname === '/';
    const isMeetingPage = pathname?.includes('/meeting-details');
    const isSettingsPage = pathname === '/settings';

    return (
      <TooltipProvider>
        <div className="flex flex-col items-center space-y-4 mt-4">
          <Logo isCollapsed={isCollapsed} doodlePath={doodlePath} doodleDate={doodleDate} />

          <Tooltip>
            <TooltipTrigger asChild>
              <button
                onClick={() => router.push('/')}
                className={`p-2 rounded-lg transition-colors duration-150 ${isHomePage ? 'bg-gray-100 dark:bg-ink-800' : 'hover:bg-gray-100 dark:hover:bg-ink-800'
                  }`}
              >
                <Home className="w-5 h-5 text-gray-600 dark:text-ink-300" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="right">
              <p>Home</p>
            </TooltipContent>
          </Tooltip>

          <Tooltip>
            <TooltipTrigger asChild>
              <button
                onClick={handleRecordingToggle}
                disabled={isRecording}
                className={`p-2 ${isRecording ? 'bg-red-500 cursor-not-allowed' : 'bg-red-500 hover:bg-red-600'} rounded-full transition-colors duration-150 shadow-sm`}
              >
                {isRecording ? (
                  <Square className="w-5 h-5 text-white" />
                ) : (
                  <Mic className="w-5 h-5 text-white" />
                )}
              </button>
            </TooltipTrigger>
            <TooltipContent side="right">
              <p>{isRecording ? "Recording in progress..." : "Start Recording"}</p>
            </TooltipContent>
          </Tooltip>

          {betaFeatures.importAndRetranscribe && (
            <Tooltip>
              <TooltipTrigger asChild>
                <button
                  onClick={() => openImportDialog()}
                  className="p-2 rounded-lg transition-colors duration-150 hover:bg-blue-100 dark:hover:bg-blue-500/15 bg-blue-50 dark:bg-blue-500/10"
                >
                  <Upload className="w-5 h-5 text-blue-600 dark:text-blue-400" />
                </button>
              </TooltipTrigger>
              <TooltipContent side="right">
                <p>Import Audio</p>
              </TooltipContent>
            </Tooltip>
          )}

          <Tooltip>
            <TooltipTrigger asChild>
              <button
                onClick={() => {
                  if (isCollapsed) toggleCollapse();
                }}
                className={`p-2 rounded-lg transition-colors duration-150 ${isMeetingPage ? 'bg-gray-100 dark:bg-ink-800' : 'hover:bg-gray-100 dark:hover:bg-ink-800'
                  }`}
              >
                <NotebookPen className="w-5 h-5 text-gray-600 dark:text-ink-300" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="right">
              <p>Meeting Notes</p>
            </TooltipContent>
          </Tooltip>

          <Tooltip>
            <TooltipTrigger asChild>
              <button
                onClick={() => router.push('/settings')}
                className={`p-2 rounded-lg transition-colors duration-150 ${isSettingsPage ? 'bg-gray-100 dark:bg-ink-800' : 'hover:bg-gray-100 dark:hover:bg-ink-800'
                  }`}
              >
                <Settings className="w-5 h-5 text-gray-600 dark:text-ink-300" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="right">
              <p>Settings</p>
            </TooltipContent>
          </Tooltip>
        </div>
      </TooltipProvider>
    );
  };

  const findMatchingSnippet = (itemId: string) => {
    if (!searchQuery.trim() || !searchResults.length) return null;
    return searchResults.find(result => result.id === itemId);
  };

  return (
    <div className="fixed top-0 left-0 h-screen z-40">
      <button
        onClick={toggleCollapse}
        aria-label={isCollapsed ? 'Expand sidebar' : 'Collapse sidebar'}
        className="absolute -right-4 top-20 z-50 p-1 bg-white dark:bg-ink-900 hover:bg-gray-100 dark:hover:bg-ink-800 rounded-full shadow-lg border"
      >
        {isCollapsed ? (
          <ChevronRightCircle className="w-6 h-6" />
        ) : (
          <ChevronLeftCircle className="w-6 h-6" />
        )}
      </button>

      <div
        className={`h-screen bg-white dark:bg-ink-900 border-r shadow-sm flex flex-col transition-all duration-300 ${isCollapsed ? 'w-16' : 'w-64'
          }`}
      >
        <div className="flex-shrink-0 flex items-center">
          <div className="flex-1">
            {!isCollapsed && (
              <div className="p-3">
                <Logo isCollapsed={isCollapsed} />

                <div className="relative mb-1">
                  <InputGroup>
                    <InputGroupInput
                      placeholder='Search meeting content...'
                      value={searchQuery}
                      onChange={(e) => handleSearchChange(e.target.value)}
                    />
                    <InputGroupAddon>
                      <SearchIcon />
                    </InputGroupAddon>
                    {searchQuery && (
                      <InputGroupAddon align={'inline-end'}>
                        <InputGroupButton onClick={() => handleSearchChange('')}>
                          <X />
                        </InputGroupButton>
                      </InputGroupAddon>
                    )}
                  </InputGroup>
                </div>
              </div>
            )}
          </div>
        </div>

        <div className="flex-1 flex flex-col min-h-0">
          <div className="flex-shrink-0">
            {!isCollapsed && (
              <div
                onClick={() => router.push('/')}
                className="p-3 text-lg font-semibold items-center hover:bg-gray-100 dark:hover:bg-ink-800 h-10 flex mx-3 mt-3 rounded-lg cursor-pointer"
              >
                <Home className="w-4 h-4 mr-2" />
                <span>Home</span>
              </div>
            )}
          </div>

          <div className="flex-1 flex flex-col min-h-0">
            {renderCollapsedIcons()}
            {!isCollapsed && (
              <>
                <div className="flex-shrink-0">
                  <div className="flex items-center transition-all duration-150 p-3 text-lg font-semibold h-10 mx-3 mt-3 rounded-lg">
                    <NotebookPen className="w-4 h-4 mr-2 text-gray-600 dark:text-ink-300" />
                    <span className="text-gray-700 dark:text-ink-200">Meeting Notes</span>
                    {searchQuery && isSearching && (
                      <span className="ml-2 text-xs text-blue-500 dark:text-blue-400 animate-pulse">Searching...</span>
                    )}
                  </div>
                </div>

                <div className="flex-1 overflow-y-auto custom-scrollbar min-h-0">
                  <div className="mx-3">
                    {filteredMeetings.map((meeting) => {
                      const isActive = currentMeeting?.id === meeting.id;
                      const matchingResult = findMatchingSnippet(meeting.id);

                      return (
                        <div
                          key={meeting.id}
                          className={`flex items-center transition-all duration-150 group px-3 py-2 my-0.5 rounded-md text-sm ${
                            isActive
                              ? 'bg-blue-100 dark:bg-blue-500/15 text-blue-700 dark:text-blue-300 font-medium'
                              : matchingResult
                                ? 'bg-yellow-50 dark:bg-yellow-500/10'
                                : 'hover:bg-gray-50 dark:hover:bg-ink-800/50'
                          } cursor-pointer`}
                          style={{ paddingLeft: '24px' }}
                          onClick={() => {
                            setCurrentMeeting({ id: meeting.id, title: meeting.title });
                            router.push(`/meeting-details?id=${meeting.id}`);
                          }}
                        >
                          <div className="flex flex-col w-full">
                            <div className="flex items-center w-full">
                              <div className="flex-shrink-0 flex items-center justify-center w-6 h-6 rounded-full mr-2 bg-gray-100 dark:bg-ink-800">
                                <File className="w-3.5 h-3.5 text-gray-600 dark:text-ink-300" />
                              </div>
                              <span className="flex-1 break-words">{meeting.title}</span>
                              <div className="flex items-center gap-1 opacity-0 group-hover:opacity-100 transition-opacity duration-150">
                                <button
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    handleEditStart(meeting.id, meeting.title);
                                  }}
                                  className="hover:text-blue-600 dark:hover:text-blue-400 p-1 rounded-md hover:bg-blue-50 dark:hover:bg-blue-500/10 flex-shrink-0"
                                  aria-label="Edit meeting title"
                                >
                                  <Pencil className="w-4 h-4" />
                                </button>
                                <button
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    setDeleteModalState({ isOpen: true, itemId: meeting.id });
                                  }}
                                  className="hover:text-red-600 dark:hover:text-red-400 p-1 rounded-md hover:bg-red-50 dark:hover:bg-red-500/10 flex-shrink-0"
                                  aria-label="Delete meeting"
                                >
                                  <Trash2 className="w-4 h-4" />
                                </button>
                              </div>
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
              {isRecording ? (
                <>
                  <Square className="w-4 h-4 mr-2" />
                  <span>Recording in progress...</span>
                </>
              ) : (
                <>
                  <Mic className="w-4 h-4 mr-2" />
                  <span>Start Recording</span>
                </>
              )}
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
            {appVersion && (
              <div className="w-full flex items-center justify-center px-3 py-1 text-xs text-gray-400">
                v{appVersion}
              </div>
            )}
          </div>
        )}
      </div>

      <ConfirmationModal
        isOpen={deleteModalState.isOpen}
        text="Are you sure you want to delete this meeting? This action cannot be undone."
        onConfirm={handleDeleteConfirm}
        onCancel={() => setDeleteModalState({ isOpen: false, itemId: null })}
      />

      <Dialog open={editModalState.isOpen} onOpenChange={(open) => {
        if (!open) handleEditCancel();
      }}>
        <DialogContent className="sm:max-w-[425px]">
          <DialogTitle className="sr-only">Edit Meeting Title</DialogTitle>
          <div className="py-4">
            <h3 className="text-lg font-semibold mb-4">Edit Meeting Title</h3>
            <div className="space-y-4">
              <div>
                <label htmlFor="meeting-title" className="block text-sm font-medium text-gray-700 dark:text-ink-200 mb-2">
                  Meeting Title
                </label>
                <input
                  id="meeting-title"
                  type="text"
                  value={editingTitle}
                  onChange={(e) => setEditingTitle(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      handleEditConfirm();
                    } else if (e.key === 'Escape') {
                      handleEditCancel();
                    }
                  }}
                  className="w-full px-3 py-2 border border-gray-300 dark:border-ink-700 rounded-md focus:outline-none focus:ring-2 focus:ring-blue-500 focus:border-transparent"
                  placeholder="Enter meeting title"
                  autoFocus
                />
              </div>
            </div>
          </div>
          <DialogFooter>
            <button
              onClick={handleEditCancel}
              className="px-4 py-2 text-sm font-medium text-gray-700 dark:text-ink-200 bg-gray-100 dark:bg-ink-800 hover:bg-gray-200 dark:hover:bg-ink-700 rounded-md transition-colors"
            >
              Cancel
            </button>
            <button
              onClick={handleEditConfirm}
              className="px-4 py-2 text-sm font-medium text-white bg-blue-600 hover:bg-blue-700 rounded-md transition-colors"
            >
              Save
            </button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
};

export default Sidebar;
