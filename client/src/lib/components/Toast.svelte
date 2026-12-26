<script lang="ts">
  import {
    notifications,
    pauseNotification,
    removeNotification,
    resumeNotification,
    tellDeveloper,
    type Notification,
  } from "../stores/notifications.js";
  import { holdsToast } from "../notify-rules.js";
  import Icon from "./Icons.svelte";

  /** A button's work is the toast's last: it goes first, so what the button says is not under it. */
  function press(notification: Notification, run: () => void) {
    removeNotification(notification.id);
    run();
  }

  let stackHeight = $state(0);
  // How much room the stack takes, for a phone's open dialog to move down by
  // (the rules at the end): only while a toast is up
  $effect(() => {
    const root = document.documentElement;
    root.toggleAttribute("data-toasts", stackHeight > 0);
    if (stackHeight > 0) root.style.setProperty("--toast-room", `${stackHeight}px`);
    else root.style.removeProperty("--toast-room");
  });
</script>

<!-- Always in the page, so a screen reader is watching it before the first
     toast arrives: polite for news, an alert for an error (H5-04) -->
<div class="toast-container" aria-live="polite" bind:clientHeight={stackHeight}>
  {#each $notifications as notification (notification.id)}
    {@const report = notification.type === "error" && notification.report !== false}
    <div
      class="toast toast-{notification.type}"
      role={notification.type === "error" ? "alert" : "status"}
      onpointerenter={(e) => {
        if (holdsToast(e.pointerType)) pauseNotification(notification.id);
      }}
      onpointerleave={(e) => {
        if (holdsToast(e.pointerType)) resumeNotification(notification.id);
      }}
      onfocusin={() => pauseNotification(notification.id)}
      onfocusout={() => resumeNotification(notification.id)}
    >
      <span class="toast-message">{notification.message}</span>
      <button
        class="toast-close"
        aria-label="Dismiss"
        onclick={() => removeNotification(notification.id)}
      ><Icon name="close" size={14} /></button>
      {#if notification.action || report}
        <div class="toast-actions">
          {#if notification.action}
            {@const action = notification.action}
            <button class="toast-action" onclick={() => press(notification, action.run)}>{action.label}</button>
          {/if}
          {#if report}
            <button class="toast-action quiet" onclick={() => press(notification, () => tellDeveloper.set(notification.message))}
              >Tell the developer</button
            >
          {/if}
        </div>
      {/if}
    </div>
  {/each}
</div>

<style>
  /* Above the Stage layout's dock while it shows (`--dock-room`, StageShell.svelte): over it, a
     toast covered the camera button and the volume, and took their clicks */
  .toast-container {
    position: fixed;
    bottom: max(48px, calc(var(--dock-room, 0px) + 8px));
    right: 16px;
    max-width: calc(100% - 32px);
    display: flex;
    flex-direction: column-reverse;
    gap: 8px;
    z-index: var(--z-toast);
    pointer-events: none;
  }

  .toast {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 8px;
    padding: 10px 14px;
    border-radius: 6px;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    color: var(--text-primary);
    font-size: var(--fs-body);
    min-width: 240px;
    max-width: 380px;
    box-shadow: var(--shadow-menu);
    pointer-events: auto;
    animation: slide-in var(--dur-base) var(--ease-out);
  }

  @keyframes slide-in {
    from {
      transform: translateX(100%);
      opacity: 0;
    }
    to {
      transform: translateX(0);
      opacity: 1;
    }
  }

  /* A short touch screen (a phone on its side, or with its keyboard up): at the bottom the stack
     lay over the talk bar and what is being typed */
  @media (max-height: 720px) and (pointer: coarse) {
    .toast-container {
      top: 12px;
      bottom: auto;
      right: auto;
      left: 50%;
      transform: translateX(-50%);
      flex-direction: column;
    }

    .toast {
      animation-name: drop-in;
    }
  }

  /* At the bottom the stack covered a dialog's buttons and its error: Next on the first-run
     microphone check, the Connect error, Start sharing (device passes). Only while one is open:
     with none, the top has the header's buttons, and an error that stays took their clicks at
     the desktop app's own 800x600 (1.18.0-rc.3) */
  @media (min-width: 601px) {
    :global(body:has([aria-modal="true"])) .toast-container {
      top: 12px;
      bottom: auto;
      right: auto;
      left: 50%;
      transform: translateX(-50%);
      flex-direction: column;
    }

    :global(body:has([aria-modal="true"])) .toast {
      animation-name: drop-in;
    }
  }

  /* A phone's dialog has its buttons at the bottom too: a toast that stays (a new server's
     certificate) sat on Connect, and a tap there hit the toast (rc.2 device run). While one is
     open the stack goes to the top; with none, the top has the header's buttons, so not then */
  @media (max-width: 600px) {
    /* Across the screen between the gutters: centred from half way, a long
       one (a fingerprint) had half the width and stood three times as tall */
    :global(body:has([aria-modal="true"])) .toast-container {
      top: calc(12px + var(--safe-top));
      bottom: auto;
      right: 16px;
      left: 16px;
      transform: none;
      align-items: center;
      flex-direction: column;
    }

    :global(body:has([aria-modal="true"])) .toast {
      animation-name: drop-in;
    }

    /* ...and the dialog moves down under the stack: at the top a toast that
       stays covered the form's first fields instead (rc.3 device run). Its
       backdrop makes the room, and the dialog fits the rest */
    :global(html[data-toasts] body:has([aria-modal="true"]) :not(body):has(> [aria-modal="true"])) {
      padding-top: calc(var(--toast-room) + 20px + var(--safe-top));
    }

    :global(html[data-toasts] body:has([aria-modal="true"]) [aria-modal="true"]) {
      max-height: calc(var(--window-h, 100dvh) - 52px - var(--toast-room) - var(--safe-top));
    }
  }

  @keyframes drop-in {
    from {
      transform: translateY(-100%);
      opacity: 0;
    }
    to {
      transform: translateY(0);
      opacity: 1;
    }
  }

  /* What kind of news, as a dot before the words (the role says it to a
     screen reader) */
  .toast::before {
    content: "";
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex-shrink: 0;
    background: var(--toast-kind);
  }

  .toast-info {
    --toast-kind: var(--text-secondary);
  }

  .toast-warning {
    --toast-kind: var(--warning);
  }

  .toast-error {
    --toast-kind: var(--danger);
  }

  .toast-message {
    /* The words, their dot and the close button on one line, the buttons under them */
    flex: 1 1 60%;
    /* A fingerprint or a link has no spaces to break at; on a phone it ran
       off the screen */
    overflow-wrap: anywhere;
    min-width: 0;
  }

  .toast-actions {
    flex-basis: 100%;
    display: flex;
    flex-wrap: wrap;
    gap: 4px 16px;
    /* Under the words, past the dot */
    padding-left: 16px;
  }

  .toast-action {
    background: none;
    border: none;
    padding: 2px 0;
    color: var(--text-primary);
    font-size: var(--fs-sm);
    font-weight: 600;
    text-decoration: underline;
    text-underline-offset: 2px;
    cursor: pointer;
  }

  .toast-action.quiet {
    color: var(--text-secondary);
    font-weight: 400;
  }

  .toast-action:hover {
    color: var(--text-primary);
  }

  @media (pointer: coarse) {
    .toast-action,
    .toast-close {
      min-height: 44px;
      min-width: 44px;
    }
  }

  .toast-close {
    display: flex;
    align-items: center;
    justify-content: center;
    background: transparent;
    border: none;
    color: var(--text-secondary);
    cursor: pointer;
    padding: 5px;
    border-radius: 3px;
    flex-shrink: 0;
  }

  .toast-close:hover {
    color: var(--text-primary);
    background: var(--bg-hover);
  }
</style>
