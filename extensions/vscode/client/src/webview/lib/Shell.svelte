<script lang="ts">
    import type { Snippet } from 'svelte';
    import { orientations } from '../graph/layout';
    import { preferences } from './preferences.svelte';

    let {
        title,
        subtitle,
        hasSelection,
        onclear,
        toolbar,
        sidebar,
        children,
    }: {
        title: string;
        subtitle: string;
        hasSelection: boolean;
        onclear: () => void;
        toolbar: Snippet;
        sidebar: Snippet;
        children: Snippet;
    } = $props();

    function onkeydown(event: KeyboardEvent): void {
        // Popups close on Escape first and mark the event as handled.
        if (event.key === 'Escape' && !event.defaultPrevented) {
            onclear();
        }
    }
</script>

<svelte:window {onkeydown} />

<header>
    <strong>{title}</strong>
    <span class="muted subtitle" title={subtitle}>{subtitle}</span>
    <div class="toolbar">
        {@render toolbar()}
        <select
            title="Layout"
            aria-label="Layout"
            bind:value={preferences.orientation}
        >
            {#each orientations as { value, label } (value)}
                <option {value}>{label}</option>
            {/each}
        </select>
        <button
            title="Clear selection (Esc)"
            disabled={!hasSelection}
            onclick={onclear}>Clear</button
        >
        <button
            title={preferences.sidebar ? 'Hide details' : 'Show details'}
            aria-expanded={preferences.sidebar}
            onclick={() => (preferences.sidebar = !preferences.sidebar)}
            >{preferences.sidebar ? 'Details ⟩' : '⟨ Details'}</button
        >
    </div>
</header>
<main class:collapsed={!preferences.sidebar}>
    <div class="canvas">{@render children()}</div>
    {#if preferences.sidebar}
        <aside>{@render sidebar()}</aside>
    {/if}
</main>

<style>
    header {
        display: flex;
        align-items: center;
        gap: 12px;
        height: 44px;
        padding: 0 12px;
        border-bottom: 1px solid var(--vscode-panel-border);
    }

    .subtitle {
        flex: 1;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .toolbar {
        display: flex;
        align-items: center;
        gap: 4px;
    }

    main {
        display: grid;
        grid-template-columns: minmax(0, 1fr) 280px;
        height: calc(100vh - 44px);
    }

    main.collapsed {
        grid-template-columns: minmax(0, 1fr);
    }

    .canvas {
        min-width: 0;
        min-height: 0;
    }

    aside {
        overflow: auto;
        padding: 12px;
        border-left: 1px solid var(--vscode-panel-border);
        background: var(--vscode-sideBar-background);
    }

    @media (max-width: 720px) {
        main {
            grid-template-columns: 1fr;
        }

        aside {
            display: none;
        }
    }
</style>
