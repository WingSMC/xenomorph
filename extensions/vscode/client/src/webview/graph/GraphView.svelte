<script lang="ts">
    import type { ModuleGraph, ModuleNode } from '../../shared/protocol';
    import { textWidth } from '../lib/measure';
    import PanZoom from '../lib/PanZoom.svelte';
    import { preferences } from '../lib/preferences.svelte';
    import Shell from '../lib/Shell.svelte';
    import { post } from '../lib/vscode';
    import { defaultLayoutOptions, edgePath, orientedLayout } from './layout';

    let { graph }: { graph: ModuleGraph } = $props();

    const { nodeWidth: W, nodeHeight: H } = defaultLayoutOptions;
    // Must match the `.name` and `.node text` styles below.
    const NAME_FONT = '600 13px var(--vscode-editor-font-family)';
    const TEXT_FONT = '11px var(--vscode-font-family)';
    const PADDING = 12;
    const path = $derived(edgePath(preferences.orientation));

    const modules = $derived(new Map(graph.modules.map((m) => [m.path, m])));
    const widths = $derived(
        new Map(
            graph.modules.map((m) => {
                const [dir, name] = splitPath(m.path);
                const text = Math.max(
                    textWidth(dir, TEXT_FONT),
                    textWidth(name, NAME_FONT),
                    textWidth(details(m), TEXT_FONT),
                );
                return [m.path, Math.max(W, text + 2 * PADDING)];
            }),
        ),
    );
    const layout = $derived(
        orientedLayout(
            graph.modules.map((m) => m.path),
            graph.imports.map((edge) => ({
                from: edge.importer,
                to: edge.imported,
            })),
            {
                ...defaultLayoutOptions,
                radialRoots: [graph.entry],
                widthOf: (id) => widths.get(id) ?? W,
            },
            preferences.orientation,
        ),
    );

    let canvas: PanZoom;
    let selected = $state<string>();
    let hovered = $state<string>();
    const focus = $derived(hovered ?? selected);

    const importsOf = (id: string) =>
        graph.imports.filter((e) => e.importer === id).map((e) => e.imported);
    const importersOf = (id: string) =>
        graph.imports.filter((e) => e.imported === id).map((e) => e.importer);

    const related = $derived(
        focus
            ? new Set([focus, ...importsOf(focus), ...importersOf(focus)])
            : undefined,
    );
    const current = $derived(selected ? modules.get(selected) : undefined);

    function open(module: ModuleNode): void {
        selected = module.path;
        post({ type: 'open', path: module.absolutePath });
    }

    function onkeydown(event: KeyboardEvent, module: ModuleNode): void {
        if (event.key === 'Enter') {
            open(module);
        } else if (event.key === ' ') {
            event.preventDefault();
            selected = module.path;
        }
    }

    function severity({ diagnostics }: ModuleNode): string {
        return diagnostics.errors
            ? 'error'
            : diagnostics.warnings
              ? 'warning'
              : '';
    }

    function splitPath(id: string): [string, string] {
        const slash = id.lastIndexOf('/');
        return [id.slice(0, slash + 1), id.slice(slash + 1)];
    }

    function plural(count: number, noun: string): string {
        return `${count} ${noun}${count === 1 ? '' : 's'}`;
    }

    function details({ declarations, diagnostics }: ModuleNode): string {
        const parts = [plural(declarations, 'declaration')];
        if (diagnostics.errors) parts.push(plural(diagnostics.errors, 'error'));
        if (diagnostics.warnings)
            parts.push(plural(diagnostics.warnings, 'warning'));
        return parts.join(' · ');
    }
</script>

<Shell
    title="Module graph"
    subtitle="{plural(graph.moduleCount, 'module')} · {plural(
        graph.importCount,
        'import',
    )} · entry {graph.entry}"
    hasSelection={!!selected}
    onclear={() => (selected = undefined)}
>
    {#snippet toolbar()}
        <button title="Zoom out" onclick={() => canvas.zoomBy(0.8)}>−</button>
        <button title="Fit to view" onclick={() => canvas.fit()}>Fit</button>
        <button title="Zoom in" onclick={() => canvas.zoomBy(1.25)}>+</button>
    {/snippet}

    {#snippet sidebar()}
        {#if current}
            <h2>Module</h2>
            <p class="name">{current.path}{current.entry ? ' (entry)' : ''}</p>
            <p class="muted mono file">{current.absolutePath}</p>
            <p>
                {plural(current.declarations, 'declaration')} ·
                {plural(current.diagnostics.errors, 'error')} ·
                {plural(current.diagnostics.warnings, 'warning')}
            </p>
            <button onclick={() => open(current)}>Open module</button>
            {#each [['Imports', importsOf(current.path)], ['Imported by', importersOf(current.path)]] as const as [heading, ids] (heading)}
                <h2>{heading} ({ids.length})</h2>
                <ul>
                    {#each ids as id (id)}
                        <li>
                            <button
                                class="link"
                                title="Double-click to open"
                                onclick={() => (selected = id)}
                                ondblclick={() => open(modules.get(id)!)}
                            >
                                {id}
                            </button>
                        </li>
                    {/each}
                </ul>
            {/each}
        {:else}
            <p class="muted">
                Click a module to select it, double-click to open it. Arrows
                point from a module to the modules it imports.
                {#if preferences.orientation === 'radial'}
                    Rings show distance from the entry module.
                {:else}
                    Modules that are only imported sit in the last column.
                {/if}
            </p>
        {/if}
    {/snippet}

    <PanZoom
        bind:this={canvas}
        width={layout.width}
        height={layout.height}
        label="Module dependency graph"
        onbackgroundclick={() => (selected = undefined)}
    >
        {#snippet defs()}
            <marker
                id="arrow"
                viewBox="0 0 10 10"
                refX="9"
                refY="5"
                markerWidth="7"
                markerHeight="7"
                orient="auto"
            >
                <path d="M0,0 L10,5 L0,10 z" />
            </marker>
        {/snippet}

        {#each layout.edges as edge (`${edge.from}>${edge.to}`)}
            <path
                class="edge"
                class:cyclic={edge.cyclic}
                class:dim={related &&
                    !(edge.from === focus || edge.to === focus)}
                class:lit={edge.from === focus || edge.to === focus}
                d={path(edge.points)}
                marker-end="url(#arrow)"
            />
        {/each}

        {#if !layout.nodes.length}
            <text class="muted-text" x="0" y="0">No modules were loaded.</text>
        {/if}

        {#each layout.nodes as node (node.id)}
            {@const module = modules.get(node.id)!}
            {@const [dir, name] = splitPath(node.id)}
            {@const w = widths.get(node.id) ?? W}
            <g
                class="node {severity(module)}"
                class:entry={module.entry}
                class:selected={selected === node.id}
                class:dim={related && !related.has(node.id)}
                transform="translate({node.x - w / 2} {node.y - H / 2})"
                role="button"
                tabindex="0"
                aria-label={node.id}
                onclick={() => (selected = node.id)}
                ondblclick={() => open(module)}
                onkeydown={(e) => onkeydown(e, module)}
                onpointerenter={() => (hovered = node.id)}
                onpointerleave={() => (hovered = undefined)}
            >
                <title>{module.absolutePath}</title>
                <rect width={w} height={H} rx="4" />
                <text class="dir" x={PADDING} y="20">
                    {dir || (module.entry ? 'entry' : '')}
                </text>
                <text class="name" x={PADDING} y="38">{name}</text>
                <text class="meta" x={PADDING} y="52">{details(module)}</text>
            </g>
        {/each}
    </PanZoom>
</Shell>

<style>
    marker path {
        fill: var(--vscode-editorLineNumber-foreground);
    }

    .edge {
        fill: none;
        stroke: var(--vscode-editorLineNumber-foreground);
        stroke-width: 1.2;
        opacity: 0.7;
        transition: opacity 120ms;
    }

    .edge.cyclic {
        stroke: var(--vscode-editorWarning-foreground);
        stroke-dasharray: 4 3;
    }

    .edge.lit {
        stroke: var(--vscode-focusBorder);
        stroke-width: 2;
        opacity: 1;
    }

    .edge.dim,
    .node.dim {
        opacity: 0.2;
    }

    .node {
        cursor: pointer;
        transition: opacity 120ms;
    }

    .node:focus {
        outline: none;
    }

    .node rect {
        fill: var(--vscode-editorWidget-background);
        stroke: var(--vscode-editorWidget-border, var(--vscode-panel-border));
    }

    .node.entry rect {
        stroke: var(--vscode-textLink-foreground);
        stroke-width: 2;
    }

    .node.warning rect {
        stroke: var(--vscode-editorWarning-foreground);
        stroke-width: 2;
    }

    .node.error rect {
        stroke: var(--vscode-editorError-foreground);
        stroke-width: 2;
    }

    .node:hover rect,
    .node:focus-visible rect,
    .node.selected rect {
        fill: var(--vscode-list-hoverBackground);
        stroke: var(--vscode-focusBorder);
        stroke-width: 2;
    }

    .node text {
        font-size: 11px;
    }

    .dir,
    .meta,
    .muted-text {
        fill: var(--vscode-descriptionForeground);
    }

    .node .name {
        fill: var(--vscode-foreground);
        font-family: var(--vscode-editor-font-family);
        font-size: 13px;
        font-weight: 600;
    }

    p.name {
        margin: 0 0 4px;
        font-weight: 600;
        overflow-wrap: anywhere;
    }

    .file {
        overflow-wrap: anywhere;
    }

    ul {
        margin: 0 0 16px;
        padding: 0;
        list-style: none;
    }

    p + button {
        margin-bottom: 16px;
    }

    .link {
        padding: 2px 0;
        border: none;
        color: var(--vscode-textLink-foreground);
        background: none;
        text-align: left;
        font-family: var(--vscode-editor-font-family);
    }

    .link:hover {
        text-decoration: underline;
        background: none;
    }
</style>
