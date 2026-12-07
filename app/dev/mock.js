// Development only. Lets the UI be opened in a plain browser, without the
// app, by answering its commands with fixture data. It is outside the `ui`
// folder, so it is not part of the built app.
//
// Serve the `app` folder with any static file server and open
// /ui/index.html?scene=NAME, where NAME is one of: empty, found, pairing,
// searching, linked, remembered, controlling, blocked, refused, permissions,
// second, nomouse.

const mac = {
  id: 'b1'.repeat(32),
  fingerprint: '7C2E-91AF-03D5-B86A',
  name: 'Studio-Mac',
  os: 'macos',
  paired: true,
  linked: true,
  status: 'connected',
  address: '192.168.1.42',
  latencyMs: 1,
  localControls: true,
  peerEdge: 'right',
  activity: 'idle',
  error: null,
};

const base = {
  deviceName: 'WORKSTATION',
  fingerprint: 'A41B-5F0C-22E9-D713',
  os: 'windows',
  build: 'dev',
  port: 51234,
  address: '192.168.1.20',
  discoveryError: null,
  inputError: null,
  checkUpdates: false,
  pairing: null,
  pairingNotice: null,
  peers: [],
};

const unpaired = { ...mac, paired: false, linked: false, status: 'available', address: '192.168.1.42:50911', latencyMs: null };

const scenes = {
  empty: () => base,
  found: () => ({ ...base, peers: [unpaired] }),
  pairing: () => ({
    ...base,
    peers: [unpaired],
    pairing: { code: '482913', expiresAtMs: Date.now() + 104000 },
    pairingNotice: 'A wrong code was entered on the other device. The code has changed.',
  }),
  searching: () => ({
    ...base,
    peers: [{ ...mac, status: 'searching', latencyMs: null, address: '192.168.1.42:50911' }],
  }),
  linked: () => ({ ...base, peers: [mac] }),
  remembered: () => ({
    ...base,
    peers: [
      { ...mac, linked: false, status: 'available', latencyMs: null, address: '192.168.1.42:50911' },
      { ...mac, id: 'cd'.repeat(32), name: 'Old-Laptop', os: 'windows', linked: false, status: 'away', latencyMs: null, address: null },
    ],
  }),
  controlling: () => ({ ...base, peers: [{ ...mac, activity: 'controlling', peerEdge: 'left' }] }),
  blocked: () => ({
    ...base,
    os: 'macos',
    deviceName: 'Studio-Mac',
    inputError:
      'macOS has not granted LanBridge the Accessibility permission, so it cannot share the keyboard and mouse.',
    peers: [{ ...mac, name: 'WORKSTATION', os: 'windows', localControls: false, peerEdge: 'top' }],
  }),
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
  nomouse: () => ({ ...base, peers: [{ ...mac, localControls: false, peerEdge: 'bottom', activity: 'controlled' }] }),
};

const scene = new URLSearchParams(location.search).get('scene') || 'linked';
let state = (scenes[scene] || scenes.linked)();
const perms =
  scene === 'permissions'
    ? { required: true, accessibility: true, inputMonitoring: false }
    : { required: false, accessibility: true, inputMonitoring: true };
const listeners = [];

function change(next) {
  state = next;
  for (const handler of listeners) handler({ payload: state });
}

async function invoke(command, args = {}) {
  switch (command) {
    case 'get_state':
      return state;
    case 'startup':
      return { alreadyRunning: scene === 'second' };
    case 'use_running':
      return undefined;
    case 'replace_running':
      await new Promise((r) => setTimeout(r, 1200));
      throw 'The other copy did not close. Close it yourself, then open LanBridge again.';
    case 'privileges':
      return { elevated: state.os === 'windows' ? false : null };
    case 'pointer':
      return { notDrawn: scene === 'nomouse' };
    case 'permissions':
      return perms;
    case 'start_pairing':
      return change({ ...state, pairing: { code: '482913', expiresAtMs: Date.now() + 120000 }, pairingNotice: null });
    case 'cancel_pairing':
      return change({ ...state, pairing: null, pairingNotice: null });
    case 'set_role':
      return change({
        ...state,
        peers: state.peers.map((p) => (p.id === args.id ? { ...p, localControls: args.localControls } : p)),
      });
    case 'set_layout':
      return change({
        ...state,
        peers: state.peers.map((p) => (p.id === args.id ? { ...p, peerEdge: args.peerEdge } : p)),
      });
    case 'set_check_updates':
      return change({ ...state, checkUpdates: args.on });
    case 'check_update':
      await new Promise((r) => setTimeout(r, 400));
      return { current: 'dev', latest: 'abc1234', available: true };
    case 'install_update':
      await new Promise((r) => setTimeout(r, 1500));
      throw 'this is the browser preview, so there is nothing to replace';
    case 'download_update':
      await new Promise((r) => setTimeout(r, 600));
      return 'C:\\Users\\you\\Downloads\\lanbridge-windows-x64-abc1234.exe';
    case 'unpair':
      return change({
        ...state,
        peers: state.peers.map((p) =>
          p.id === args.id ? { ...p, linked: false, status: 'available', latencyMs: null, activity: 'idle' } : p,
        ),
      });
    case 'pair_again':
      return change({
        ...state,
        peers: state.peers.map((p) => (p.id === args.id ? { ...p, linked: true, status: 'connected', latencyMs: 1 } : p)),
      });
    case 'forget':
      return change({ ...state, peers: state.peers.filter((p) => p.id !== args.id) });
    case 'pair_with':
      throw 'the code did not match, or pairing is not open on the other device';
    case 'connect_to':
      throw 'no answer from the other device';
    default:
      return undefined;
  }
}

window.__TAURI__ = {
  core: { invoke },
  event: { listen: async (_name, handler) => listeners.push(handler) },
};
