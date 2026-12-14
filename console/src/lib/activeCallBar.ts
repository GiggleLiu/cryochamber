/**
 * Process-local action bridge for the active voice call's minimized top bar so
 * both the underlying page and any open modal `<Sheet>` (Transcript, Plan,
 * Controls, Settings) can mute or hang up the live session without duplicating
 * WebSocket ownership.
 */
export interface ActiveCallBarControls {
  toggleMute: () => void
  hangup: () => void
}

let activeControls: ActiveCallBarControls | null = null

export function registerActiveCallBarControls(controls: ActiveCallBarControls): () => void {
  activeControls = controls
  return () => {
    if (activeControls === controls) activeControls = null
  }
}

export function triggerActiveCallMuteToggle(): void {
  activeControls?.toggleMute()
}

export function triggerActiveCallHangup(): void {
  activeControls?.hangup()
}
