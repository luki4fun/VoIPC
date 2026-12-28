<!-- The mark of a message that came as a member's copy (`kind: "shared"`), beside its writer's name
     wherever that stands: its row, a quote of it, a search hit, the pinned list. -->
<span
  class="shared-tag"
  title="From a member's copy of this channel's past. Who wrote it and when is their word for it — nothing signs a message, so there is nothing to check it against."
>shared</span>

<style>
  /* Second-hand: a member's copy of what was said before we arrived. Drawn in
     the divider's own language — the divider is what introduces it — so it
     reads as a quieter kind of message rather than a broken one. */
  .shared-tag {
    flex-shrink: 0;
    font-size: var(--fs-micro);
    color: var(--text-secondary);
    border: 1px solid var(--border);
    padding: 1px 5px;
    border-radius: 3px;
    text-transform: uppercase;
    letter-spacing: 0.5px;
  }
</style>
