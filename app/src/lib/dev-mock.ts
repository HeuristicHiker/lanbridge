// Development only: lets `npm run dev` render the UI in a plain browser,
// without the Tauri shell, by answering the app's commands with fixture data.
// Pick a scene with `?scene=`: empty, found, pairing, searching, linked,
// refused, permissions. The production build never loads this file.

import { mockIPC } from '@tauri-apps/api/mocks';
import type { Peer, Permissions, Snapshot } from './api';

const mac: Peer = {
  id: 'b1'.repeat(32),
  fingerprint: '7C2E-91AF-03D5-B86A',
  name: 'Studio-Mac',
  os: 'macos',
  paired: true,
  status: 'connected',
  address: '192.168.1.42',
  latencyMs: 1,
  localControls: true,
  error: null,
};

const base: Snapshot = {
  deviceName: 'WORKSTATION',
  fingerprint: 'A41B-5F0C-22E9-D713',
  os: 'windows',
  build: 'dev',
  port: 51234,
  addresses: ['192.168.1.20'],
  discoveryError: null,
  pairing: null,
  pairingNotice: null,
  peers: [],
};

const unpaired: Peer = { ...mac, paired: false, status: 'available', address: '192.168.1.42:50911', latencyMs: null };

const scenes: Record<string, () => Snapshot> = {
  empty: () => base,
  found: () => ({ ...base, peers: [unpaired] }),
  pairing: () => ({
    ...base,
    peers: [unpaired],
    pairing: { code: '482913', expiresAtMs: Date.now() + 104_000 },
    pairingNotice: 'A wrong code was entered on the other device. The code has changed.',
  }),
  searching: () => ({ ...base, peers: [{ ...mac, status: 'searching', latencyMs: null, address: '192.168.1.42:50911' }] }),
  linked: () => ({ ...base, peers: [mac] }),
  refused: () => ({
    ...base,
    peers: [
      {
        ...mac,
        status: 'searching',
        latencyMs: null,
        error: 'the other device refused the connection; it may have unpaired this one',
      },
    ],
  }),
  permissions: () => ({ ...base, os: 'macos', deviceName: 'Studio-Mac' }),
};

export function install() {
  const scene = new URLSearchParams(location.search).get('scene') ?? 'linked';
  let state = (scenes[scene] ?? scenes.linked)();
  const perms: Permissions =
    scene === 'permissions'
      ? { required: true, accessibility: true, inputMonitoring: false }
      : { required: false, accessibility: true, inputMonitoring: true };

  mockIPC(
    (cmd, args) => {
      const a = (args ?? {}) as Record<string, unknown>;
      switch (cmd) {
        case 'get_state':
          return state;
        case 'permissions':
          return perms;
        case 'start_pairing':
          state = { ...state, pairing: { code: '482913', expiresAtMs: Date.now() + 120_000 }, pairingNotice: null };
          return;
        case 'cancel_pairing':
          state = { ...state, pairing: null, pairingNotice: null };
          return;
        case 'set_role':
          state = { ...state, peers: state.peers.map((p) => (p.id === a.id ? { ...p, localControls: a.localControls as boolean } : p)) };
          return;
        case 'unpair':
          state = { ...state, peers: state.peers.filter((p) => p.id !== a.id) };
          return;
        case 'pair_with':
          throw 'the code did not match, or pairing is not open on the other device';
        case 'connect_to':
          throw 'no answer from the other device';
        default:
          return;
      }
    },
    { shouldMockEvents: true },
  );

  // The real backend pushes a snapshot on every change; here the page polls
  // its own fixture so button presses show up.
  setInterval(async () => {
    const { emit } = await import('@tauri-apps/api/event');
    emit('state', state);
  }, 300);
}
