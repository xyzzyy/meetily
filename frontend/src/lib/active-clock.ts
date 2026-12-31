/** Active recording time (without pauses), as one backend snapshot reported it. */
export interface ActiveClock {
  seconds: number;
  running: boolean;
  sampledAt: number; // performance.now() when the snapshot arrived
}

/** Active seconds now. The result depends only on the snapshot and the current time. */
export function activeSeconds(clock: ActiveClock | null): number {
  if (!clock) return 0;
  return clock.seconds + (clock.running ? (performance.now() - clock.sampledAt) / 1000 : 0);
}
