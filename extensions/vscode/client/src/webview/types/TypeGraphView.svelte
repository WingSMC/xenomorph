<script lang="ts">
    import type { TypeGraphViewData, TypeNode } from '../../shared/protocol';
    import {
        defaultLayoutOptions,
        edgePath,
        orientedLayout,
    } from '../graph/layout';
    import { textWidth } from '../lib/measure';
    import PanZoom from '../lib/PanZoom.svelte';
    import { preferences } from '../lib/preferences.svelte';
    import Shell from '../lib/Shell.svelte';
    import { post } from '../lib/vscode';
    import { typeSubgraph } from './subgraph';
    import TypePicker from './TypePicker.svelte';

    let { data }: { data: TypeGraphViewData } = $props();

    const options = { ...defaultLayoutOptions, nodeWidth: 180, nodeHeight: 44 };
    const { nodeWidth: W, nodeHeight: H } = options;
    // Must match the `.name` and `.meta` styles below.
    const NAME_FONT = '600 13px var(--vscode-editor-font-family)';
    const META_FONT = '11px var(--vscode-font-family)';
    const PADDING = 12;
    const path = $derived(edgePath(preferences.orientation));

    const types = $derived(new Map(data.graph.types.map((t) => [t.name, t])));
    // svelte-ignore state_referenced_locally
    let roots = $state<string[]>([...data.roots]);
    let showExternal = $state(true);
    let excluded = $state<string[]>([]);

    const subgraph = $derived(
        typeSubgraph(
            roots,
            data.graph.dependencies,
            (name) =>
                roots.includes(name) ||
                (!excluded.includes(name) &&
                    (showExternal || !!types.get(name)?.module)),
        ),
    );
    const ids = $derived([
        ...new Set([...subgraph.dependents, ...subgraph.dependencies]),
    ]);
    const widths = $derived(
        new Map(
            ids.map((id) => [
                id,
                Math.max(
                    W,
                    2 * PADDING +
                        Math.max(
                            textWidth(id, NAME_FONT),
                            textWidth(origin(types.get(id)), META_FONT),
                        ),
                ),
            ]),
        ),
    );
    const layout = $derived(
        orientedLayout(
            ids,
            subgraph.edges.map((e) => ({
                from: e.dependent,
                to: e.dependency,
            })),
            {
                ...options,
                radialRoots: roots,
                widthOf: (id) => widths.get(id) ?? W,
            },
            preferences.orientation,
        ),
    );

    let canvas: PanZoom;
    let selected = $state<string>();
    let hovered = $state<string>();
    const focus = $derived(hovered ?? selected);

    const uses = (name: string) =>
        data.graph.dependencies
            .filter((e) => e.dependent === name)
            .map((e) => e.dependency);
    const usedBy = (name: string) =>
        data.graph.dependencies
            .filter((e) => e.dependency === name)
            .map((e) => e.dependent);

    const related = $derived(
        focus
            ? new Set([
                  focus,
                  ...subgraph.edges
                      .filter((e) => e.dependent === focus)
                      .map((e) => e.dependency),
                  ...subgraph.edges
                      .filter((e) => e.dependency === focus)
                      .map((e) => e.dependent),
              ])
            : undefined,
    );
    const current = $derived(selected ? types.get(selected) : undefined);

    function open(name: string): void {
        selected = name;
        const type = types.get(name);
        if (type?.absolutePath) {
            post({
                type: 'open',
                path: type.absolutePath,
                position: { line: type.line, character: type.column },
            });
        }
    }

    function onkeydown(event: KeyboardEvent, name: string): void {
        if (event.key === 'Enter') {
            open(name);
        } else if (event.key === ' ') {
            event.preventDefault();
            selected = name;
        } else if (event.key === 'Delete' && !roots.includes(name)) {
            hide(name);
        }
    }

    function hide(name: string): void {
        excluded = [...excluded.filter((e) => e !== name), name];
        if (selected === name) selected = undefined;
        if (hovered === name) hovered = undefined;
    }

    function unhide(name?: string): void {
        excluded = name ? excluded.filter((e) => e !== name) : [];
    }

    function role(name: string): string {
        if (roots.includes(name)) return 'root';
        if (subgraph.dependents.has(name)) return 'dependent';
        return 'dependency';
    }

    function origin(type: TypeNode | undefined): string {
        return type?.module ?? 'built-in / plugin';
    }

    function plural(count: number, noun: string): string {
        return `${count} ${noun}${count === 1 ? '' : 's'}`;
    }
</script>

<Shell
    title="Type graph"
    subtitle={roots.length
        ? `${roots.join(', ')} · used by ${plural(
              subgraph.dependents.size - roots.length,
              'type',
          )} · uses ${plural(subgraph.dependencies.size - roots.length, 'type')}`
        : 'No types selected'}
    hasSelection={!!selected}
    onclear={() => (selected = undefined)}
>
    {#snippet toolbar()}
        <TypePicker types={data.graph.types} bind:selected={roots} />
        <label class="toggle" title="Show built-in and plugin types">
            <input type="checkbox" bind:checked={showExternal} /> Built-ins
        </label>
        <button title="Zoom out" onclick={() => canvas.zoomBy(0.8)}>−</button>
        <button title="Fit to view" onclick={() => canvas.fit()}>Fit</button>
        <button title="Zoom in" onclick={() => canvas.zoomBy(1.25)}>+</button>
    {/snippet}

    {#snippet sidebar()}
        {#if current}
            <h2>Type</h2>
            <p class="name">{current.name}</p>
            <p class="muted mono file">
                {current.absolutePath ?? origin(current)}
            </p>
            <div class="actions">
                {#if current.absolutePath}
                    <button onclick={() => open(current.name)}>
                        Open declaration
                    </button>
                {/if}
                {#if !roots.includes(current.name)}
                    <button onclick={() => (roots = [current.name])}>
                        Focus on this type
                    </button>
                    <button
                        title="Hide this type and what is only reachable through it (Delete)"
                        onclick={() => hide(current.name)}
                    >
                        Hide
                    </button>
                {/if}
            </div>
            {#each [['Uses', uses(current.name)], ['Used by', usedBy(current.name)]] as const as [heading, names] (heading)}
                <h2>{heading} ({names.length})</h2>
                <ul>
                    {#each names as name (name)}
                        <li>
                            <button
                                class="link"
                                title="Double-click to open"
                                onclick={() => (selected = name)}
                                ondblclick={() => open(name)}
                            >
                                {name}
                            </button>
                            <span class="muted">{origin(types.get(name))}</span>
                        </li>
                    {/each}
                </ul>
            {/each}
        {:else}
            <p class="muted">
                Arrows point from a type to the types it uses.
                {#if preferences.orientation === 'radial'}
                    Selected types sit at the center. Each ring adds one step in
                    either direction.
                {:else}
                    Types using the selected {roots.length === 1
                        ? 'type'
                        : 'types'} come first, the types {roots.length === 1
                        ? 'it relies'
                        : 'they rely'} on last.
                {/if}
                Click a type to select it, double-click to open its declaration.
                Press Delete to hide it along with what is only reachable through
                it.
            </p>
        {/if}
        {#if excluded.length}
            <h2 class="hidden-heading">
                Hidden ({excluded.length})
                <button class="link" onclick={() => unhide()}>Show all</button>
            </h2>
            <ul>
                {#each excluded as name (name)}
                    <li class="hidden-entry">
                        <span class="mono">{name}</span>
                        <button class="link" onclick={() => unhide(name)}>
                            Show
                        </button>
                    </li>
                {/each}
            </ul>
        {/if}
    {/snippet}

    <PanZoom
        bind:this={canvas}
        width={layout.width}
        height={layout.height}
        label="Type dependency graph"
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

        {#if !roots.length}
            <text class="meta" x="0" y="0">
                Select types with the Types picker above.
            </text>
        {/if}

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

        {#each layout.nodes as node (node.id)}
            {@const type = types.get(node.id)}
            {@const w = widths.get(node.id) ?? W}
            <g
                class="node {role(node.id)}"
                class:external={!type?.module}
                class:selected={selected === node.id}
                class:dim={related && !related.has(node.id)}
                transform="translate({node.x - w / 2} {node.y - H / 2})"
                role="button"
                tabindex="0"
                aria-label={node.id}
                onclick={() => (selected = node.id)}
                ondblclick={() => open(node.id)}
                onkeydown={(e) => onkeydown(e, node.id)}
                onpointerenter={() => (hovered = node.id)}
                onpointerleave={() => (hovered = undefined)}
            >
                <title>{type?.absolutePath ?? origin(type)}</title>
                <rect width={w} height={H} rx="4" />
                <text class="name" x={PADDING} y="19">{node.id}</text>
                <text class="meta" x={PADDING} y="35">{origin(type)}</text>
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

    .hidden-heading {
        display: flex;
        justify-content: space-between;
        align-items: baseline;
    }

    .hidden-entry {
        display: flex;
        align-items: center;
        gap: 8px;
    }

    .hidden-entry .mono {
        flex: 1;
        overflow-wrap: anywhere;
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

    .node.external rect {
        stroke-dasharray: 4 3;
    }

    .node.root rect {
        stroke: var(--vscode-textLink-foreground);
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

    .meta {
        fill: var(--vscode-descriptionForeground);
    }

    .node .name {
        fill: var(--vscode-foreground);
        font-family: var(--vscode-editor-font-family);
        font-size: 13px;
        font-weight: 600;
    }

    .toggle {
        display: flex;
        align-items: center;
        gap: 4px;
        margin-right: 8px;
    }

    p.name {
        margin: 0 0 4px;
        font-weight: 600;
        overflow-wrap: anywhere;
    }

    .file {
        overflow-wrap: anywhere;
    }

    .actions {
        display: flex;
        flex-wrap: wrap;
        gap: 4px;
        margin-bottom: 16px;
    }

    ul {
        margin: 0 0 16px;
        padding: 0;
        list-style: none;
    }

    li .muted {
        margin-left: 6px;
        font-size: 11px;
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
