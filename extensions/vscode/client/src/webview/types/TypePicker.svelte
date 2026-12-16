<script lang="ts">
    import type { TypeNode } from '../../shared/protocol';

    let {
        types,
        selected = $bindable(),
        label = 'Types',
        title = 'Select the types to inspect',
    }: {
        types: readonly TypeNode[];
        selected: string[];
        label?: string;
        title?: string;
    } = $props();

    let open = $state(false);
    let filter = $state('');
    let root: HTMLElement;
    let search = $state<HTMLInputElement>();

    // Workspace types first, then built-in and plugin types.
    const sorted = $derived(
        [...types].sort(
            (a, b) =>
                Number(!a.module) - Number(!b.module) ||
                a.name.localeCompare(b.name),
        ),
    );
    const visible = $derived.by(() => {
        const query = filter.trim().toLowerCase();
        return query
            ? sorted.filter(
                  (type) =>
                      type.name.toLowerCase().includes(query) ||
                      type.module?.toLowerCase().includes(query),
              )
            : sorted;
    });

    $effect(() => {
        if (open) search?.focus();
    });

    function toggle(name: string): void {
        selected = selected.includes(name)
            ? selected.filter((n) => n !== name)
            : [...selected, name];
    }

    function onpointerdown(event: PointerEvent): void {
        if (open && !root.contains(event.target as Node)) open = false;
    }

    // Capture phase, so the view does not also clear its selection.
    function onkeydowncapture(event: KeyboardEvent): void {
        if (open && event.key === 'Escape') {
            event.preventDefault();
            open = false;
        }
    }
</script>

<svelte:window {onpointerdown} {onkeydowncapture} />

<div class="picker" bind:this={root}>
    <button {title} aria-expanded={open} onclick={() => (open = !open)}>
        {label} ({selected.length}) ▾
    </button>
    {#if open}
        <div class="popup">
            <div class="row">
                <input
                    type="search"
                    placeholder="Filter types"
                    aria-label="Filter types"
                    bind:this={search}
                    bind:value={filter}
                />
                <button
                    disabled={!selected.length}
                    onclick={() => (selected = [])}
                >
                    None
                </button>
            </div>
            <ul>
                {#each visible as type (type.name)}
                    <li>
                        <label>
                            <input
                                type="checkbox"
                                checked={selected.includes(type.name)}
                                onchange={() => toggle(type.name)}
                            />
                            <span class="mono">{type.name}</span>
                            <span class="muted">
                                {type.module ?? 'built-in / plugin'}
                            </span>
                        </label>
                    </li>
                {:else}
                    <li class="muted">No matching types.</li>
                {/each}
            </ul>
        </div>
    {/if}
</div>

<style>
    .picker {
        position: relative;
    }

    .popup {
        position: absolute;
        z-index: 10;
        top: calc(100% + 4px);
        right: 0;
        display: flex;
        flex-direction: column;
        width: 340px;
        max-height: 60vh;
        border: 1px solid
            var(--vscode-widget-border, var(--vscode-panel-border));
        background: var(--vscode-editorWidget-background);
        box-shadow: 0 2px 8px var(--vscode-widget-shadow);
    }

    .row {
        display: flex;
        gap: 4px;
        padding: 6px;
    }

    .row input {
        flex: 1;
        min-width: 0;
    }

    ul {
        margin: 0;
        padding: 0 0 6px;
        overflow: auto;
        list-style: none;
    }

    li {
        padding: 2px 8px;
    }

    label {
        display: flex;
        align-items: center;
        gap: 6px;
        cursor: pointer;
    }

    label .muted {
        margin-left: auto;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
        font-size: 11px;
    }

    li:hover {
        background: var(--vscode-list-hoverBackground);
    }
</style>
