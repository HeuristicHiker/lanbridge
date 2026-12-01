import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

export type PeerStatus = 'connected' | 'connecting' | 'searching' | 'available';

export interface Peer {
  /** The device's public key in hex. */
  id: string;
  fingerprint: string;
  name: string;
  os: string;
  paired: boolean;
  status: PeerStatus;
  address: string | null;
  latencyMs: number | null;
  /** True when this machine holds the keyboard and mouse. */
  localControls: boolean;
  error: string | null;
}

export interface Snapshot {
  deviceName: string;
  fingerprint: string;
  os: string;
  build: string;
  port: number;
  addresses: string[];
  discoveryError: string | null;
  pairing: { code: string; expiresAtMs: number } | null;
  pairingNotice: string | null;
  peers: Peer[];
}

export interface Permissions {
  /** False on systems with no such permissions (Windows). */
  required: boolean;
  accessibility: boolean;
  inputMonitoring: boolean;
}

export type Permission = 'accessibility' | 'inputMonitoring';

export const api = {
  state: () => invoke<Snapshot>('get_state'),
  onState: (handler: (snapshot: Snapshot) => void): Promise<UnlistenFn> =>
    listen<Snapshot>('state', (event) => handler(event.payload)),
  startPairing: () => invoke<void>('start_pairing'),
  cancelPairing: () => invoke<void>('cancel_pairing'),
  /** `target` is a discovered device's id or an `address:port`. */
  pairWith: (target: string, code: string) => invoke<void>('pair_with', { target, code }),
  unpair: (id: string) => invoke<void>('unpair', { id }),
  connectTo: (address: string) => invoke<void>('connect_to', { address }),
  setRole: (id: string, localControls: boolean) => invoke<void>('set_role', { id, localControls }),
  permissions: () => invoke<Permissions>('permissions'),
  requestPermission: (permission: Permission) => invoke<void>('request_permission', { permission }),
  openPermissionSettings: (permission: Permission) => invoke<void>('open_permission_settings', { permission }),
};

export function osLabel(os: string): string {
  if (os === 'windows') return 'Windows';
  if (os === 'macos') return 'macOS';
  return 'Unknown system';
}

/** Tauri rejects with the command's error string. */
export function message(error: unknown): string {
  return typeof error === 'string' ? error : error instanceof Error ? error.message : String(error);
}
