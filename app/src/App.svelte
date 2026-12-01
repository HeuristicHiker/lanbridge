<script lang="ts">
  import { onMount } from 'svelte';
  import { api, message, osLabel, type Peer, type Permissions, type Snapshot } from './lib/api';
  import PermissionsView from './lib/Permissions.svelte';

  let snap = $state<Snapshot | null>(null);
  let fatal = $state<string | null>(null);
  let perms = $state<Permissions | null>(null);
  let permsSkipped = $state(false);
  let now = $state(Date.now());

  /** The one inline form open at a time, and what it is for. */
  type Form =
    | { kind: 'pair'; id: string; name: string }
    | { kind: 'pairByAddress' }
    | { kind: 'address'; id: string; name: string };
  let form = $state<Form | null>(null);
  let code = $state('');
  let address = $state('');
  let busy = $state(false);
  let formError = $state<string | null>(null);
  let confirmingUnpair = $state<string | null>(null);

  onMount(() => {
    let disposed = false;
    let unlisten = () => {};
    api.onState((s) => (snap = s)).then((stop) => (disposed ? stop() : (unlisten = stop)));
    api.state().then(
      (s) => (snap = s),
      (e) => (fatal = message(e)),
    );
    const refreshPerms = () =>
      api.permissions().then(
        (p) => (perms = p),
        () => {},
      );
    refreshPerms();
    const timer = setInterval(() => {
      now = Date.now();
      if (perms?.required) refreshPerms();
    }, 1000);
    return () => {
      disposed = true;
      unlisten();
      clearInterval(timer);
    };
  });

  const paired = $derived(snap?.peers.filter((p) => p.paired) ?? []);
  const available = $derived(snap?.peers.filter((p) => !p.paired) ?? []);
  const linked = $derived(paired.find((p) => p.status === 'connected') ?? null);
  const focus = $derived(linked ?? paired[0] ?? null);
  const needsPerms = $derived(!!perms?.required && !(perms.accessibility && perms.inputMonitoring));

  const status = $derived.by(() => {
    if (linked) {
      const ms = linked.latencyMs;
      return { tone: 'done', text: ms === null ? 'Connected' : `Connected · ${ms < 1 ? '<1' : ms} ms` };
    }
    if (focus?.status === 'connecting') return { tone: '', text: 'Connecting' };
    if (focus) return { tone: '', text: 'Searching the network' };
    return { tone: '', text: 'No device paired' };
  });

  const pairingLeft = $derived.by(() => {
    if (!snap?.pairing) return '';
    const s = Math.max(0, Math.ceil((snap.pairing.expiresAtMs - now) / 1000));
    return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
  });

  function open(next: Form) {
    form = next;
    code = '';
    address = '';
    formError = null;
  }

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!form || busy) return;
    busy = true;
    formError = null;
    try {
      if (form.kind === 'pair') await api.pairWith(form.id, code);
      else if (form.kind === 'pairByAddress') await api.pairWith(address, code);
      else await api.connectTo(address);
      form = null;
    } catch (e) {
      formError = message(e);
    } finally {
      busy = false;
    }
  }

  function unpair(peer: Peer) {
    if (confirmingUnpair !== peer.id) {
      confirmingUnpair = peer.id;
      setTimeout(() => {
        if (confirmingUnpair === peer.id) confirmingUnpair = null;
      }, 4000);
      return;
    }
    confirmingUnpair = null;
    api.unpair(peer.id);
  }

  function focusOnMount(node: HTMLInputElement) {
    node.focus();
  }

  /** Focuses the first input inside the node when it appears. */
  function focusChild(node: HTMLElement) {
    node.querySelector('input')?.focus();
  }
</script>

{#snippet codeField()}
  <input
    class="code-input"
    bind:value={code}
    placeholder="000000"
    inputmode="numeric"
    autocomplete="off"
    maxlength="7"
    aria-label="Pairing code"
  />
{/snippet}

{#snippet formTail(action: string, ready: boolean)}
  <button class="primary" type="submit" disabled={busy || !ready}>{busy ? 'Working' : action}</button>
  <button type="button" onclick={() => (form = null)} disabled={busy}>Cancel</button>
{/snippet}

{#snippet failure()}
  {#if formError}<p class="error">Failed: {formError}</p>{/if}
{/snippet}

{#if fatal}
  <main>
    <header>
      <p class="brand">LanBridge</p>
      <h1>Cannot start</h1>
    </header>
    <p class="error selectable">Failed: {fatal}</p>
  </main>
{:else if !snap}
  <main></main>
{:else if perms && needsPerms && !permsSkipped}
  <PermissionsView {perms} onskip={() => (permsSkipped = true)} />
{:else}
  <main>
    <header>
      <p class="brand">LanBridge</p>
      <h1 title={focus?.name}>{focus ? focus.name : 'Pair a device'}</h1>
      <p class="status"><span class="dot {status.tone}"></span>{status.text}</p>
    </header>

    {#if needsPerms}
      <p class="banner">
        <span><span class="notice">Needs attention.</span> macOS permissions are missing, so input sharing cannot work on this Mac.</span>
        <button class="quiet" onclick={() => (permsSkipped = false)}>Review</button>
      </p>
    {/if}
    {#if snap.discoveryError}
      <p class="banner">
        <span><span class="notice">Needs attention.</span> Automatic discovery is off ({snap.discoveryError}). Pair by address instead.</span>
      </p>
    {/if}

    {#if linked}
      <section class="pane block">
        <h2>Keyboard and mouse belong to</h2>
        <div class="segmented" role="radiogroup" aria-label="Which machine has the keyboard and mouse">
          <button role="radio" aria-checked={linked.localControls} onclick={() => api.setRole(linked.id, true)}>
            This device
          </button>
          <button role="radio" aria-checked={!linked.localControls} onclick={() => api.setRole(linked.id, false)}>
            {linked.name}
          </button>
        </div>
        <p class="caption">
          <span class="notice">Preview build.</span> The machines connect and keep this choice in sync, but
          input is not shared yet.
        </p>
      </section>
    {/if}

    <section class="pane">
      <div class="pane-head"><h2>Devices</h2></div>

      {#each paired as peer (peer.id)}
        <div class="row">
          <div class="who">
            <span class="name">{peer.name}</span>
            <span class="caption">{osLabel(peer.os)}{peer.address ? ` · ${peer.address}` : ''}</span>
          </div>
          {#if peer.status === 'connected'}
            <span class="done">Connected</span>
          {:else if peer.status === 'connecting'}
            <span class="label">Connecting</span>
          {:else}
            <span class="label">Searching</span>
          {/if}
          <button onclick={() => unpair(peer)}>{confirmingUnpair === peer.id ? 'Confirm unpair' : 'Unpair'}</button>
        </div>
        {#if peer.error}
          <p class="row-note error">Refused: {peer.error}</p>
        {/if}
        {#if peer.status !== 'connected'}
          {#if form?.kind === 'address' && form.id === peer.id}
            <form class="inline" onsubmit={submit}>
              <p class="label">Type the address shown under "This device" on {peer.name}.</p>
              <div class="fields">
                <input class="grow" bind:value={address} placeholder="192.168.1.20:51234" autocomplete="off" aria-label="Address and port" use:focusOnMount />
                {@render formTail('Connect', address.trim().length > 0)}
              </div>
              {@render failure()}
            </form>
          {:else}
            <p class="row-note caption">
              Open LanBridge on {peer.name} and it connects by itself.
              <button class="quiet" onclick={() => open({ kind: 'address', id: peer.id, name: peer.name })}>Enter its address</button>
            </p>
          {/if}
        {/if}
      {/each}

      {#each available as peer (peer.id)}
        <div class="row">
          <div class="who">
            <span class="name">{peer.name}</span>
            <span class="caption">{osLabel(peer.os)}{peer.address ? ` · ${peer.address}` : ''}</span>
          </div>
          <span class="label">Not paired</span>
          <button class="primary" onclick={() => open({ kind: 'pair', id: peer.id, name: peer.name })} disabled={form?.kind === 'pair' && form.id === peer.id}>Pair</button>
        </div>
        {#if form?.kind === 'pair' && form.id === peer.id}
          <form class="inline" onsubmit={submit}>
            <p class="label">On {peer.name}, choose "Show pairing code" and type the code here.</p>
            <div class="fields">
              <span use:focusChild>{@render codeField()}</span>
              {@render formTail('Pair', code.replace(/\D/g, '').length === 6)}
            </div>
            {@render failure()}
          </form>
        {/if}
      {/each}

      {#if snap.peers.length === 0}
        <p class="empty label">
          No other device found yet. Open LanBridge on the other machine and it appears here within a few
          seconds.
        </p>
      {/if}

      {#if form?.kind === 'pairByAddress'}
        <form class="inline" onsubmit={submit}>
          <p class="label">Type the address and pairing code shown on the other device.</p>
          <div class="fields">
            <input class="grow" bind:value={address} placeholder="192.168.1.20:51234" autocomplete="off" aria-label="Address and port" use:focusOnMount />
            {@render codeField()}
          </div>
          <div class="fields">
            {@render formTail('Pair', address.trim().length > 0 && code.replace(/\D/g, '').length === 6)}
          </div>
          {@render failure()}
        </form>
      {:else}
        <div class="pane-foot">
          <button class="quiet" onclick={() => open({ kind: 'pairByAddress' })}>Pair by address</button>
        </div>
      {/if}
    </section>

    <section class="pane block">
      <h2>This device</h2>
      <dl>
        <dt>Name</dt>
        <dd>{snap.deviceName}</dd>
        <dt>Address</dt>
        <dd class="selectable">
          {#each snap.addresses as ip (ip)}
            <span>{ip}:{snap.port}</span>
          {:else}
            <span class="notice">No network connection</span>
          {/each}
        </dd>
        <dt>Key</dt>
        <dd class="selectable">{snap.fingerprint}</dd>
      </dl>

      {#if snap.pairing}
        <div class="pairing">
          <p class="code selectable" aria-label="Pairing code">{snap.pairing.code.slice(0, 3)} {snap.pairing.code.slice(3)}</p>
          <p class="caption">Type this on the other device. Expires in {pairingLeft}.</p>
          <div><button onclick={() => api.cancelPairing()}>Close pairing</button></div>
        </div>
      {:else}
        <div><button onclick={() => api.startPairing()}>Show pairing code</button></div>
      {/if}
      {#if snap.pairingNotice}
        <p><span class="notice">Needs attention.</span> {snap.pairingNotice}</p>
      {/if}
    </section>

    <footer class="caption">
      Build {snap.build}. Closing this window quits LanBridge; nothing keeps running.
    </footer>
  </main>
{/if}

<style>
  main {
    height: 100%;
    overflow-y: auto;
    padding: 28px 20px 16px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .brand {
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.14em;
    text-transform: uppercase;
    color: var(--text-3);
    margin-bottom: 6px;
  }

  .status {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 8px;
    color: var(--text-2);
  }

  .banner {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: 12px;
    padding: 10px 12px;
    border: 1px solid var(--line);
    border-radius: var(--radius);
  }

  .block {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 14px;
  }

  .pane-head {
    padding: 14px 14px 10px;
  }

  .pane-foot {
    padding: 12px 14px;
    border-top: 1px solid var(--line);
  }

  .row {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 14px;
    border-top: 1px solid var(--line);
  }

  .who {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }

  .who > * {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .name {
    font-size: 14px;
    font-weight: 500;
  }

  .row-note {
    padding: 0 14px 10px;
  }

  .empty {
    padding: 12px 14px 14px;
    border-top: 1px solid var(--line);
  }

  .inline {
    display: flex;
    flex-direction: column;
    gap: 10px;
    margin: 0;
    padding: 12px 14px;
    border-top: 1px solid var(--line);
    background: var(--ground);
  }

  .fields {
    display: flex;
    gap: 8px;
  }

  .grow {
    flex: 1;
  }

  .code-input {
    width: 96px;
    font-size: 15px;
    font-weight: 500;
    letter-spacing: 0.16em;
    text-align: center;
  }

  .segmented {
    display: flex;
  }

  .segmented button {
    flex: 1;
    min-width: 0;
    height: 32px;
    overflow: hidden;
    text-overflow: ellipsis;
    color: var(--text-2);
  }

  .segmented button:first-child {
    border-radius: var(--radius) 0 0 var(--radius);
  }

  .segmented button:last-child {
    border-radius: 0 var(--radius) var(--radius) 0;
    margin-left: -1px;
  }

  .segmented button[aria-checked='true'] {
    position: relative;
    border-color: var(--accent);
    color: var(--accent);
    font-weight: 600;
  }

  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 6px 16px;
    margin: 0;
  }

  dt {
    color: var(--text-2);
  }

  dd {
    margin: 0;
    display: flex;
    flex-direction: column;
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .pairing {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding-top: 12px;
    border-top: 1px solid var(--line);
  }

  .code {
    font-size: 34px;
    font-weight: 500;
    line-height: 1;
    letter-spacing: 0.08em;
  }

  footer {
    margin-top: auto;
    padding-top: 4px;
  }
</style>
