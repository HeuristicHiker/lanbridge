<script lang="ts">
  import { api, type Permission, type Permissions } from './api';

  let { perms, onskip }: { perms: Permissions; onskip: () => void } = $props();

  const items: { id: Permission; title: string; why: string }[] = [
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

  async function grant(permission: Permission) {
    // The first request makes macOS show its own prompt and adds LanBridge
    // to the list; opening the pane covers every later time.
    await api.requestPermission(permission);
    await api.openPermissionSettings(permission);
  }
</script>

<main>
  <header>
    <p class="brand">LanBridge</p>
    <h1>Permissions</h1>
    <p class="lead">
      macOS needs your approval before one machine's keyboard and mouse can work on another. LanBridge
      uses these only while it is open.
    </p>
  </header>

  <section class="pane">
    {#each items as item (item.id)}
      <div class="item">
        <div class="head">
          <span class="title">{item.title}</span>
          {#if perms[item.id]}
            <span class="done">Granted</span>
          {:else}
            <span class="notice">Not granted</span>
          {/if}
        </div>
        <p class="label">{item.why}</p>
        {#if !perms[item.id]}
          <div><button class="primary" onclick={() => grant(item.id)}>Grant in Settings</button></div>
        {/if}
      </div>
    {/each}
    <div class="item">
      <div class="head"><span class="title">Local network</span></div>
      <p class="label">
        macOS also asks once whether LanBridge may find devices on your local network. Choose Allow, or
        the two machines cannot see each other.
      </p>
    </div>
  </section>

  <p class="caption">
    This screen closes by itself once both are granted. If a switch is on in System Settings but still
    reads "Not granted" here, quit LanBridge and open it again.
  </p>

  <div><button class="quiet" onclick={onskip}>Skip for now</button></div>
</main>

<style>
  main {
    height: 100%;
    overflow-y: auto;
    padding: 28px 20px 20px;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .brand {
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.14em;
    text-transform: uppercase;
    color: var(--text-3);
    margin-bottom: 6px;
  }

  .lead {
    margin-top: 10px;
    color: var(--text-2);
    max-width: 44ch;
  }

  .item {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 14px;
  }

  .item + .item {
    border-top: 1px solid var(--line);
  }

  .head {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: 12px;
  }

  .title {
    font-size: 14px;
    font-weight: 600;
  }
</style>
