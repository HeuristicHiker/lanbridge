// The LanBridge window. Plain JavaScript with no build step and no libraries.
//
// The Rust side owns all state and pushes a complete snapshot whenever it
// changes; this file only draws it and sends the user's choices back.
//
// Device names and addresses come from other machines, so everything is put
// on the page as text nodes, never as HTML.

/** State that lives only in the window. */
const ui = {
  snap: null,
  fatal: null,
  perms: null,
  /** Set when this launch found another copy already running: {busy, error}. */
  second: null,
  /** On Windows, whether the app runs as administrator; null elsewhere, undefined until asked. */
  elevated: undefined,
  /** True while Windows draws no pointer on this PC because it has no mouse. */
  pointerNotDrawn: false,
  permsSkipped: false,
  /** The one inline form open at a time: {kind: 'pair'|'pairByAddress'|'address', id?, name?}. */
  form: null,
  code: '',
  address: '',
  busy: false,
  formError: null,
  /** True while the other machine's box is being dragged in the layout pane. */
  dragging: false,
  /** The arrangement just chosen, shown until the app confirms it. */
  pendingEdge: null,
  /** Update check: {state: 'idle'|'checking'|'current'|'available'|'downloading'|'downloaded'|'installing'|'error', latest, path, error}. */
  update: { state: 'idle' },
  checkedAtLaunch: false,
};

let invoke;

const api = {
  startup: () => invoke('startup'),
  /** Keep the copy that was already running; this one closes. */
  useRunning: () => invoke('use_running'),
  /** Close the copy that was already running and start this one. */
  replaceRunning: () => invoke('replace_running'),
  state: () => invoke('get_state'),
  startPairing: () => invoke('start_pairing'),
  cancelPairing: () => invoke('cancel_pairing'),
  /** `target` is a discovered device's id or an `address:port`. */
  pairWith: (target, code) => invoke('pair_with', { target, code }),
  /** Unpairs both machines at once. The device stays remembered. */
  unpair: (id) => invoke('unpair', { id }),
  /** Pairs again with a remembered device; no code is needed. */
  pairAgain: (id) => invoke('pair_again', { id }),
  /** Deletes a device's key, so it needs a code to pair again. */
  forget: (id) => invoke('forget', { id }),
  connectTo: (address) => invoke('connect_to', { address }),
  setRole: (id, localControls) => invoke('set_role', { id, localControls }),
  /** `peerEdge`: the side of this screen the other machine sits on. */
  setLayout: (id, peerEdge) => invoke('set_layout', { id, peerEdge }),
  setCheckUpdates: (on) => invoke('set_check_updates', { on }),
  checkUpdate: () => invoke('check_update'),
  downloadUpdate: () => invoke('download_update'),
  installUpdate: () => invoke('install_update'),
  showDownload: (path) => invoke('show_download', { path }),
  permissions: () => invoke('permissions'),
  privileges: () => invoke('privileges'),
  pointer: () => invoke('pointer'),
  requestPermission: (permission) => invoke('request_permission', { permission }),
  openPermissionSettings: (permission) => invoke('open_permission_settings', { permission }),
};

/** Builds an element. Children are elements or values shown as text. */
function h(tag, props, ...children) {
  const el = document.createElement(tag);
  for (const [key, value] of Object.entries(props || {})) {
    if (value === false || value === null || value === undefined) continue;
    if (key === 'class') el.className = value;
    else if (key === 'value') el.value = value;
    else if (key === 'checked') el.checked = value === true;
    else if (key.startsWith('on')) el.addEventListener(key.slice(2), value);
    else el.setAttribute(key, value === true ? '' : value);
  }
  for (const child of children.flat(Infinity)) {
    if (child === false || child === null || child === undefined) continue;
    el.append(child instanceof Node ? child : document.createTextNode(String(child)));
  }
  return el;
}

const osLabel = (os) => (os === 'windows' ? 'Windows' : os === 'macos' ? 'macOS' : 'Unknown system');
const message = (error) => (typeof error === 'string' ? error : error && error.message ? error.message : String(error));
const digits = (text) => text.replace(/\D/g, '');

function pairingLeft() {
  if (!ui.snap || !ui.snap.pairing) return '';
  const s = Math.max(0, Math.ceil((ui.snap.pairing.expiresAtMs - Date.now()) / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

function openForm(form) {
  ui.form = form;
  ui.code = '';
  ui.address = '';
  ui.formError = null;
  render();
  const first = document.querySelector('form.inline input');
  if (first) first.focus();
}

function formReady() {
  if (!ui.form || ui.busy) return false;
  const hasCode = digits(ui.code).length === 6;
  const hasAddress = ui.address.trim().length > 0;
  if (ui.form.kind === 'pair') return hasCode;
  if (ui.form.kind === 'pairByAddress') return hasCode && hasAddress;
  return hasAddress;
}

/** Typing updates state without redrawing, so the caret never jumps. */
function typed(field, event) {
  ui[field] = event.target.value;
  const submit = document.querySelector('form.inline button[type=submit]');
  if (submit) submit.disabled = !formReady();
}

async function submit(event) {
  event.preventDefault();
  if (!formReady()) return;
  const form = ui.form;
  ui.busy = true;
  ui.formError = null;
  render();
  try {
    if (form.kind === 'pair') await api.pairWith(form.id, ui.code);
    else if (form.kind === 'pairByAddress') await api.pairWith(ui.address, ui.code);
    else await api.connectTo(ui.address);
    ui.form = null;
  } catch (error) {
    ui.formError = message(error);
  } finally {
    ui.busy = false;
    render();
  }
}


async function grant(permission) {
  // The first request makes macOS show its own prompt and adds LanBridge to
  // the list; opening the pane covers every later time.
  await api.requestPermission(permission);
  await api.openPermissionSettings(permission);
}

// ---- Updates ----

async function checkUpdate() {
  ui.update = { state: 'checking' };
  render();
  try {
    const info = await api.checkUpdate();
    ui.update = { state: info.available ? 'available' : 'current', latest: info.latest };
  } catch (error) {
    ui.update = { state: 'error', error: message(error) };
  }
  render();
}

/** Replaces this copy with the new build. If it works, the app closes and
 * the new copy opens, so there is nothing more to show here. */
async function installUpdate() {
  const latest = ui.update.latest;
  ui.update = { state: 'installing', latest };
  render();
  try {
    await api.installUpdate();
  } catch (error) {
    ui.update = { state: 'error', error: message(error) };
    render();
  }
}

async function downloadUpdate() {
  const latest = ui.update.latest;
  ui.update = { state: 'downloading', latest };
  render();
  try {
    ui.update = { state: 'downloaded', latest, path: await api.downloadUpdate() };
  } catch (error) {
    ui.update = { state: 'error', error: message(error) };
  }
  render();
}

function updatesPane() {
  const u = ui.update;
  const busy = u.state === 'checking' || u.state === 'downloading' || u.state === 'installing';
  let status = null;
  if (u.state === 'checking') status = h('p', { class: 'label' }, 'Checking');
  else if (u.state === 'current') status = h('p', null, h('span', { class: 'done' }, 'Up to date.'), ` Build ${u.latest} is the newest.`);
  else if (u.state === 'available')
    status = h(
      'p',
      { class: 'update-line' },
      h('span', null, h('span', { class: 'notice' }, 'Update available.'), ` Build ${u.latest}.`),
      h(
        'span',
        { class: 'update-actions' },
        h('button', { onclick: downloadUpdate }, 'Download only'),
        h('button', { class: 'primary', onclick: installUpdate }, 'Update and restart'),
      ),
    );
  else if (u.state === 'downloading') status = h('p', { class: 'label' }, `Downloading build ${u.latest}`);
  else if (u.state === 'installing')
    status = h('p', { class: 'label' }, `Installing build ${u.latest}. LanBridge will unpair, close and reopen.`);
  else if (u.state === 'downloaded')
    status = h(
      'div',
      { class: 'update-done' },
      h('p', null, h('span', { class: 'done' }, 'Downloaded.'), ' Quit LanBridge, then open the new file in place of this one.'),
      h('p', { class: 'caption selectable' }, u.path),
      h('div', null, h('button', { onclick: () => api.showDownload(u.path) }, 'Show in folder')),
    );
  else if (u.state === 'error') status = h('p', { class: 'error' }, 'Failed: ', u.error);

  return h(
    'section',
    { class: 'pane block' },
    h('h2', null, 'Updates'),
    h(
      'div',
      { class: 'update-line' },
      h('span', null, `This is build ${ui.snap.build}.`),
      h('button', { disabled: busy, onclick: checkUpdate }, 'Check for update'),
    ),
    status,
    h(
      'label',
      { class: 'check' },
      h('input', {
        type: 'checkbox',
        checked: ui.snap.checkUpdates,
        onchange: (e) => api.setCheckUpdates(e.target.checked),
      }),
      'Check each time LanBridge opens',
    ),
    h(
      'p',
      { class: 'caption' },
      'Checking contacts github.com; nothing else in LanBridge uses the internet. "Update and restart" unpairs the other machine, replaces this copy with the new build and reopens it; pair again afterwards with one click. "Download only" saves the new build to your Downloads folder and does nothing more.',
    ),
  );
}

// ---- Layout pane ----

const EDGES = ['left', 'right', 'top', 'bottom'];

function placePeer(peer, edge) {
  ui.pendingEdge = edge;
  api.setLayout(peer.id, edge);
  render();
}

/** Which side of the stage's centre a point is on. */
function sideOf(stage, x, y) {
  const box = stage.getBoundingClientRect();
  const dx = (x - (box.left + box.width / 2)) / box.width;
  const dy = (y - (box.top + box.height / 2)) / box.height;
  if (Math.abs(dx) >= Math.abs(dy)) return dx < 0 ? 'left' : 'right';
  return dy < 0 ? 'top' : 'bottom';
}

/** Lets the other machine's box be dragged to a side of this one. */
function startDrag(event, peer) {
  const box = event.currentTarget;
  const stage = box.parentElement;
  const startX = event.clientX;
  const startY = event.clientY;
  ui.dragging = true;
  box.setPointerCapture(event.pointerId);
  box.classList.add('dragging');

  const mark = (edge) => {
    for (const slot of stage.querySelectorAll('.slot')) slot.classList.toggle('target', slot.dataset.edge === edge);
  };
  const move = (e) => {
    box.style.transform = `translate(${e.clientX - startX}px, ${e.clientY - startY}px)`;
    mark(sideOf(stage, e.clientX, e.clientY));
  };
  const finish = (e, dropped) => {
    box.removeEventListener('pointermove', move);
    box.removeEventListener('pointerup', up);
    box.removeEventListener('pointercancel', cancel);
    ui.dragging = false;
    // A press without movement is a click, not a drag.
    const moved = Math.hypot(e.clientX - startX, e.clientY - startY) > 6;
    if (dropped && moved) placePeer(peer, sideOf(stage, e.clientX, e.clientY));
    else render();
  };
  const up = (e) => finish(e, true);
  const cancel = (e) => finish(e, false);
  box.addEventListener('pointermove', move);
  box.addEventListener('pointerup', up);
  box.addEventListener('pointercancel', cancel);
}

function layoutPane(peer) {
  const edge = ui.pendingEdge || peer.peerEdge;
  const mac = ui.snap.os === 'macos';
  const chord = mac ? 'Control+Option+Shift' : 'Ctrl+Alt+Shift';
  return h(
    'section',
    { class: 'pane block' },
    h('h2', null, 'Screen arrangement'),
    h(
      'div',
      { class: 'stage' },
      EDGES.map((side) =>
        h('button', {
          class: side === edge ? `slot ${side} taken` : `slot ${side}`,
          'data-edge': side,
          'aria-label': `Place ${peer.name} on the ${side}`,
          'aria-pressed': String(side === edge),
          onclick: () => placePeer(peer, side),
        }),
      ),
      h('div', { class: 'screen me' }, 'This device'),
      h(
        'div',
        { class: `screen peer ${edge}`, title: 'Drag to rearrange', onpointerdown: (e) => startDrag(e, peer) },
        peer.name,
      ),
    ),
    h(
      'p',
      { class: 'caption' },
      `Drag ${peer.name} to the side of this screen it sits on. `,
      peer.localControls
        ? `Push the pointer off the ${edge} edge to cross over. ${chord}+Space switches without the mouse; ${chord}+Esc always brings input back here.`
        : `When ${peer.name} pushes its pointer across, its keyboard and mouse work here.`,
    ),
  );
}

// ---- Views ----

function codeField() {
  return h('input', {
    class: 'code-input',
    'data-focus': 'code',
    value: ui.code,
    placeholder: '000000',
    inputmode: 'numeric',
    autocomplete: 'off',
    maxlength: '7',
    'aria-label': 'Pairing code',
    oninput: (e) => typed('code', e),
  });
}

function addressField() {
  return h('input', {
    class: 'grow',
    'data-focus': 'address',
    value: ui.address,
    placeholder: '192.168.1.20:51234',
    autocomplete: 'off',
    spellcheck: 'false',
    'aria-label': 'Address and port',
    oninput: (e) => typed('address', e),
  });
}

function formButtons(action) {
  return [
    h('button', { class: 'primary', type: 'submit', disabled: !formReady() }, ui.busy ? 'Working' : action),
    h('button', { type: 'button', disabled: ui.busy, onclick: () => ((ui.form = null), render()) }, 'Cancel'),
  ];
}

const failure = () => ui.formError && h('p', { class: 'error' }, 'Failed: ', ui.formError);

function header(title, statusNode) {
  return h('header', null, h('p', { class: 'brand' }, 'LanBridge'), h('h1', { title }, title), statusNode);
}

function pairedRows(peer) {
  const state =
    peer.status === 'connected'
      ? h('span', { class: 'done' }, 'Connected')
      : h('span', { class: 'label' }, peer.status === 'connecting' ? 'Connecting' : 'Searching');
  const rows = [
    h(
      'div',
      { class: 'row' },
      h(
        'div',
        { class: 'who' },
        h('span', { class: 'name' }, peer.name),
        h('span', { class: 'caption' }, osLabel(peer.os), peer.address ? ` · ${peer.address}` : ''),
      ),
      state,
      // No confirmation: it takes effect at once on both machines, and
      // pairing again is one click because the device stays remembered.
      h('button', { onclick: () => api.unpair(peer.id) }, 'Unpair'),
    ),
  ];
  if (peer.error) rows.push(h('p', { class: 'row-note error' }, 'Refused: ', peer.error));
  if (peer.status !== 'connected') {
    if (ui.form && ui.form.kind === 'address' && ui.form.id === peer.id) {
      rows.push(
        h(
          'form',
          { class: 'inline', onsubmit: submit },
          h('p', { class: 'label' }, `Type the address shown under "This device" on ${peer.name}.`),
          h('div', { class: 'fields' }, addressField(), formButtons('Connect')),
          failure(),
        ),
      );
    } else {
      rows.push(
        h(
          'p',
          { class: 'row-note caption' },
          `Open LanBridge on ${peer.name} and it connects by itself. `,
          h(
            'button',
            { class: 'quiet', onclick: () => openForm({ kind: 'address', id: peer.id, name: peer.name }) },
            'Enter its address',
          ),
        ),
      );
    }
  }
  return rows;
}

/** A device that was paired before and is not now. Its key is still on
 * file, so pairing again needs no code. */
function rememberedRows(peer) {
  const here = peer.status === 'available';
  return [
    h(
      'div',
      { class: 'row' },
      h(
        'div',
        { class: 'who' },
        h('span', { class: 'name' }, peer.name),
        h('span', { class: 'caption' }, osLabel(peer.os), ' · Remembered', peer.address ? ` · ${peer.address}` : ''),
      ),
      here ? h('span', { class: 'done' }, 'Available') : h('span', { class: 'label' }, 'Not on the network'),
      h(
        'span',
        { class: 'row-actions' },
        h('button', { class: 'quiet', title: 'Delete this device. It will need a code to pair again.', onclick: () => api.forget(peer.id) }, 'Forget'),
        h('button', { class: 'primary', onclick: () => api.pairAgain(peer.id) }, 'Pair'),
      ),
    ),
    peer.error && h('p', { class: 'row-note error' }, 'Refused: ', peer.error),
    !here &&
      h('p', { class: 'row-note caption' }, `Open LanBridge on ${peer.name}. It appears here as available, and Pair needs no code.`),
  ];
}

function availableRows(peer) {
  const open = ui.form && ui.form.kind === 'pair' && ui.form.id === peer.id;
  const rows = [
    h(
      'div',
      { class: 'row' },
      h(
        'div',
        { class: 'who' },
        h('span', { class: 'name' }, peer.name),
        h('span', { class: 'caption' }, osLabel(peer.os), peer.address ? ` · ${peer.address}` : ''),
      ),
      h('span', { class: 'label' }, 'Not paired'),
      h(
        'button',
        { class: 'primary', disabled: open, onclick: () => openForm({ kind: 'pair', id: peer.id, name: peer.name }) },
        'Pair',
      ),
    ),
  ];
  if (open) {
    rows.push(
      h(
        'form',
        { class: 'inline', onsubmit: submit },
        h('p', { class: 'label' }, `On ${peer.name}, choose "Show pairing code" and type the code here.`),
        h('div', { class: 'fields' }, codeField(), formButtons('Pair')),
        failure(),
      ),
    );
  }
  return rows;
}

function mainView() {
  const snap = ui.snap;
  const paired = snap.peers.filter((p) => p.paired && p.linked);
  const remembered = snap.peers.filter((p) => p.paired && !p.linked);
  const available = snap.peers.filter((p) => !p.paired);
  const linked = paired.find((p) => p.status === 'connected') || null;
  const focus = linked || paired[0] || null;
  const needsPerms = !!ui.perms && ui.perms.required && !(ui.perms.accessibility && ui.perms.inputMonitoring);

  let status = 'No device paired';
  if (linked) {
    const ms = linked.latencyMs;
    const what =
      linked.activity === 'controlling'
        ? `Controlling ${linked.name}`
        : linked.activity === 'controlled'
          ? `Controlled by ${linked.name}`
          : 'Connected';
    status = ms === null ? what : `${what} · ${ms < 1 ? '<1' : ms} ms`;
  } else if (focus) {
    status = focus.status === 'connecting' ? 'Connecting' : 'Searching the network';
  }

  return h(
    'main',
    null,
    header(
      focus ? focus.name : 'Pair a device',
      h('p', { class: 'status' }, h('span', { class: linked ? 'dot done' : 'dot' }), status),
    ),

    needsPerms &&
      h(
        'p',
        { class: 'banner' },
        h(
          'span',
          null,
          h('span', { class: 'notice' }, 'Needs attention.'),
          ' macOS permissions are missing, so input sharing cannot work on this Mac.',
        ),
        h('button', { class: 'quiet', onclick: () => ((ui.permsSkipped = false), render()) }, 'Review'),
      ),
    snap.discoveryError &&
      h(
        'p',
        { class: 'banner' },
        h('span', null, h('span', { class: 'notice' }, 'Needs attention.'), ' ', snap.discoveryError),
      ),
    snap.inputError &&
      h('p', { class: 'banner' }, h('span', null, h('span', { class: 'notice' }, 'Needs attention.'), ' ', snap.inputError)),
    linked &&
      !linked.localControls &&
      ui.pointerNotDrawn &&
      h(
        'p',
        { class: 'banner' },
        h(
          'span',
          null,
          h('span', { class: 'notice' }, 'Needs attention.'),
          ` Windows shows no pointer on this PC because no mouse is plugged into it. ${linked.name} still moves and clicks it; you just cannot see it. To see it, plug any mouse into this PC, or turn on Mouse keys in Settings > Accessibility > Mouse. To keep the number pad typing digits, untick "Only use mouse keys when Num lock is on" there.`,
        ),
      ),

    linked &&
      h(
        'section',
        { class: 'pane block' },
        h('h2', null, 'Keyboard and mouse belong to'),
        h(
          'div',
          { class: 'segmented', role: 'radiogroup', 'aria-label': 'Which machine has the keyboard and mouse' },
          h(
            'button',
            { role: 'radio', 'aria-checked': String(linked.localControls), onclick: () => api.setRole(linked.id, true) },
            'This device',
          ),
          h(
            'button',
            { role: 'radio', 'aria-checked': String(!linked.localControls), onclick: () => api.setRole(linked.id, false) },
            linked.name,
          ),
        ),
        h(
          'p',
          { class: 'caption' },
          linked.localControls
            ? `The keyboard and mouse plugged into this machine are the ones in use.`
            : `The keyboard and mouse plugged into ${linked.name} are the ones in use.`,
        ),
      ),

    linked && layoutPane(linked),

    h(
      'section',
      { class: 'pane' },
      h('div', { class: 'pane-head' }, h('h2', null, 'Devices')),
      paired.map(pairedRows),
      remembered.map(rememberedRows),
      available.map(availableRows),
      snap.peers.length === 0 &&
        h(
          'p',
          { class: 'empty label' },
          'No other device found yet. Open LanBridge on the other machine and it appears here within a few seconds.',
        ),
      ui.form && ui.form.kind === 'pairByAddress'
        ? h(
            'form',
            { class: 'inline', onsubmit: submit },
            h('p', { class: 'label' }, 'Type the address and pairing code shown on the other device.'),
            h('div', { class: 'fields' }, addressField(), codeField()),
            h('div', { class: 'fields' }, formButtons('Pair')),
            failure(),
          )
        : h(
            'div',
            { class: 'pane-foot' },
            h('button', { class: 'quiet', onclick: () => openForm({ kind: 'pairByAddress' }) }, 'Pair by address'),
          ),
    ),

    h(
      'section',
      { class: 'pane block' },
      h('h2', null, 'This device'),
      h(
        'dl',
        null,
        h('dt', null, 'Name'),
        h('dd', null, snap.deviceName),
        h('dt', null, 'Address'),
        snap.address
          ? h('dd', { class: 'selectable' }, `${snap.address}:${snap.port}`)
          : h('dd', { class: 'notice' }, 'No network connection'),
        h('dt', null, 'Key'),
        h('dd', { class: 'selectable' }, snap.fingerprint),
      ),
      ui.elevated === false &&
        h(
          'p',
          { class: 'caption' },
          h('span', { class: 'notice' }, 'Note.'),
          ' LanBridge is running as a normal user. While the other machine controls this one, it cannot click or type in apps that are running as administrator.',
        ),
      ui.elevated === true &&
        h(
          'p',
          { class: 'caption' },
          h('span', { class: 'notice' }, 'Note.'),
          ' LanBridge is running as administrator. While the other machine controls this one, it can use apps that are running as administrator too.',
        ),
      snap.pairing
        ? h(
            'div',
            { class: 'pairing' },
            h(
              'p',
              { class: 'code selectable', 'aria-label': 'Pairing code' },
              `${snap.pairing.code.slice(0, 3)} ${snap.pairing.code.slice(3)}`,
            ),
            h(
              'p',
              { class: 'caption' },
              'Type this on the other device. Expires in ',
              h('span', { id: 'pairing-left' }, pairingLeft()),
              '.',
            ),
            h('div', null, h('button', { onclick: () => api.cancelPairing() }, 'Close pairing')),
          )
        : h('div', null, h('button', { onclick: () => api.startPairing() }, 'Show pairing code')),
      snap.pairingNotice && h('p', null, h('span', { class: 'notice' }, 'Needs attention.'), ' ', snap.pairingNotice),
    ),

    updatesPane(),

    h('footer', { class: 'caption' }, 'Closing this window unpairs the other machine and quits LanBridge; nothing keeps running.'),
  );
}

function permissionsView() {
  const items = [
    {
      id: 'accessibility',
      title: 'Accessibility',
      why: 'Lets LanBridge move the pointer and press keys on this Mac when the other machine has control, and hold your input back here while this Mac controls the other.',
    },
    {
      id: 'inputMonitoring',
      title: 'Input Monitoring',
      why: 'Lets LanBridge see what you type and click so it can pass it to the other machine while this Mac has control. Nothing is recorded or stored.',
    },
  ];
  return h(
    'main',
    null,
    h(
      'header',
      null,
      h('p', { class: 'brand' }, 'LanBridge'),
      h('h1', null, 'Permissions'),
      h(
        'p',
        { class: 'lead' },
        "macOS needs your approval before one machine's keyboard and mouse can work on another. LanBridge uses these only while it is open.",
      ),
    ),
    h(
      'section',
      { class: 'pane' },
      items.map((item) =>
        h(
          'div',
          { class: 'item' },
          h(
            'div',
            { class: 'item-head' },
            h('span', { class: 'item-title' }, item.title),
            ui.perms[item.id] ? h('span', { class: 'done' }, 'Granted') : h('span', { class: 'notice' }, 'Not granted'),
          ),
          h('p', { class: 'label' }, item.why),
          !ui.perms[item.id] &&
            h('div', null, h('button', { class: 'primary', onclick: () => grant(item.id) }, 'Grant in Settings')),
        ),
      ),
      h(
        'div',
        { class: 'item' },
        h('div', { class: 'item-head' }, h('span', { class: 'item-title' }, 'Local network')),
        h(
          'p',
          { class: 'label' },
          'macOS also asks once whether LanBridge may find devices on your local network. Choose Allow, or the two machines cannot see each other.',
        ),
      ),
    ),
    h(
      'p',
      { class: 'caption' },
      'This screen closes by itself once both are granted. If a switch is on in System Settings but still reads "Not granted" here, quit LanBridge and open it again.',
    ),
    h('div', null, h('button', { class: 'quiet', onclick: () => ((ui.permsSkipped = true), render()) }, 'Skip for now')),
  );
}

async function replaceRunning() {
  ui.second = { busy: true, error: null };
  render();
  try {
    await api.replaceRunning();
  } catch (error) {
    ui.second = { busy: false, error: message(error) };
    render();
  }
}

/** Shown instead of everything else by a second launch. */
function alreadyRunningView() {
  const s = ui.second;
  return h(
    'main',
    null,
    header('Already running', h('p', { class: 'status' }, h('span', { class: 'dot' }), 'One copy at a time')),
    h(
      'section',
      { class: 'pane block' },
      h('h2', null, 'Another copy is open'),
      h(
        'p',
        null,
        'LanBridge is already running on this machine. Two copies would both try to share the same keyboard and mouse, so only one runs at a time.',
      ),
      s.busy
        ? h('p', { class: 'label' }, 'Closing the other copy')
        : h(
            'div',
            { class: 'row-actions' },
            h('button', { class: 'primary', onclick: () => api.useRunning() }, 'Use the one already running'),
            h('button', { onclick: replaceRunning }, 'Close it and start here'),
          ),
      s.error && h('p', { class: 'error' }, 'Failed: ', s.error),
      h(
        'p',
        { class: 'caption' },
        '"Use the one already running" closes this window and brings the other forward. "Close it and start here" quits the other copy, which unpairs it, and opens this one in its place.',
      ),
    ),
  );
}

function view() {
  if (ui.second) return alreadyRunningView();
  if (ui.fatal) {
    return h('main', null, header('Cannot start', null), h('p', { class: 'error selectable' }, 'Failed: ', ui.fatal));
  }
  if (!ui.snap) return h('main', null);
  const needsPerms = !!ui.perms && ui.perms.required && !(ui.perms.accessibility && ui.perms.inputMonitoring);
  return needsPerms && !ui.permsSkipped ? permissionsView() : mainView();
}

/** Redraws the window, keeping the focused field, its caret and the scroll position. */
function render() {
  // Redrawing would pull the box out from under the pointer mid-drag.
  if (ui.dragging) return;
  const root = document.getElementById('app');
  const active = document.activeElement;
  const focusKey = active && active.dataset ? active.dataset.focus : null;
  const caret = focusKey ? [active.selectionStart, active.selectionEnd] : null;
  const scrolled = root.firstElementChild ? root.firstElementChild.scrollTop : 0;

  root.replaceChildren(view());

  root.firstElementChild.scrollTop = scrolled;
  if (focusKey) {
    const again = root.querySelector(`[data-focus="${focusKey}"]`);
    if (again) {
      again.focus();
      again.setSelectionRange(caret[0], caret[1]);
    }
  }
}

function start() {
  invoke = window.__TAURI__.core.invoke;
  // A second launch shows one question and starts nothing else.
  api.startup().then(
    (startup) => {
      if (startup && startup.alreadyRunning) {
        ui.second = { busy: false, error: null };
        render();
      } else {
        run();
      }
    },
    () => run(),
  );
}

function run() {
  window.__TAURI__.event.listen('state', (event) => {
    ui.snap = event.payload;
    // The app has the last word on the arrangement.
    ui.pendingEdge = null;
    render();
  });
  api.state().then(
    (snap) => {
      ui.snap = snap;
      render();
      // Only if the user has asked for it does opening the app reach out.
      if (snap.checkUpdates && !ui.checkedAtLaunch) {
        ui.checkedAtLaunch = true;
        checkUpdate();
      }
    },
    (error) => ((ui.fatal = message(error)), render()),
  );

  let lastPerms = '';
  const refreshPerms = () =>
    api.permissions().then((perms) => {
      ui.perms = perms;
      const now = JSON.stringify(perms);
      if (now !== lastPerms) {
        lastPerms = now;
        render();
      }
    });
  refreshPerms();
  api.privileges().then((privileges) => {
    ui.elevated = privileges ? privileges.elevated : null;
    render();
  });
  // A mouse can be plugged in, or Mouse keys turned on, at any time.
  const refreshPointer = () =>
    api.pointer().then((pointer) => {
      const notDrawn = !!pointer && pointer.notDrawn === true;
      if (notDrawn !== ui.pointerNotDrawn) {
        ui.pointerNotDrawn = notDrawn;
        render();
      }
    });
  refreshPointer();
  setInterval(() => {
    // Only the countdown text changes each second; nothing is redrawn.
    const left = document.getElementById('pairing-left');
    if (left) left.textContent = pairingLeft();
    if (ui.perms && ui.perms.required) refreshPerms();
    if (ui.snap && ui.snap.os === 'windows') refreshPointer();
  }, 1000);
}

if (window.__TAURI__) {
  start();
} else {
  // Opened in a plain browser during development: stand in for the app.
  import('../dev/mock.js').then(start);
}
