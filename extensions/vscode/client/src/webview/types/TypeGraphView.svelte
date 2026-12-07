<script lang="ts">
    import { curveBumpX, line } from 'd3-shape';
    import type { TypeGraphViewData, TypeNode } from '../../shared/protocol';
    import {
        defaultLayoutOptions,
        layoutGraph,
        type Point,
    } from '../graph/layout';
    import PanZoom from '../lib/PanZoom.svelte';
    import Shell from '../lib/Shell.svelte';
    import { post } from '../lib/vscode';
    import { typeSubgraph } from './subgraph';

    let { data }: { data: TypeGraphViewData } = $props();

    const options = { ...defaultLayoutOptions, nodeWidth: 180, nodeHeight: 44 };
    const { nodeWidth: W, nodeHeight: H } = options;
    const path = line<Point>(
        (p) => p.x,
        (p) => p.y,
    ).curve(curveBumpX);

    const types = $derived(new Map(data.graph.types.map((t) => [t.name, t])));
    // svelte-ignore state_referenced_locally
    let roots = $state<string[]>([...data.roots]);
    let showExternal = $state(true);

    const subgraph = $derived(
        typeSubgraph(
            roots,
            data.graph.dependencies,
            (name) =>
                showExternal ||
                roots.includes(name) ||
                !!types.get(name)?.module,
        ),
    );
    const ids = $derived([
        ...new Set([...subgraph.dependents, ...subgraph.dependencies]),
    ]);
    const layout = $derived(
        layoutGraph(
            ids,
            subgraph.edges.map((e) => ({
                from: e.dependent,
                to: e.dependency,
            })),
            options,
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

    function choose(name: string): void {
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
    subtitle="{roots.join(', ')} · used by {plural(
        subgraph.dependents.size - roots.length,
        'type',
    )} · uses {plural(subgraph.dependencies.size - roots.length, 'type')}"
>
    {#snippet toolbar()}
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
            {#if !roots.includes(current.name)}
                <button onclick={() => (roots = [current.name])}
                    >Focus on this type</button
                >
            {/if}
            {#each [['Uses', uses(current.name)], ['Used by', usedBy(current.name)]] as const as [heading, names] (heading)}
                <h2>{heading} ({names.length})</h2>
                <ul>
                    {#each names as name (name)}
                        <li>
                            <button class="link" onclick={() => choose(name)}
                                >{name}</button
                            >
                            <span class="muted">{origin(types.get(name))}</span>
                        </li>
                    {/each}
                </ul>
            {/each}
        {:else}
            <p class="muted">
                Arrows point from a type to the types it uses. Types using the
                selected
                {roots.length === 1 ? 'type' : 'types'} sit on the left, the types
                {roots.length === 1 ? 'it relies' : 'they rely'} on on the right.
                Click a type to open its declaration.
            </p>
        {/if}
    {/snippet}

    <PanZoom
        bind:this={canvas}
        width={layout.width}
        height={layout.height}
        label="Type dependency graph"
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

        {#each layout.nodes as node (node.id)}
            {@const type = types.get(node.id)}
            <g
                class="node {role(node.id)}"
                class:external={!type?.module}
                class:selected={selected === node.id}
                class:dim={related && !related.has(node.id)}
                transform="translate({node.x - W / 2} {node.y - H / 2})"
                role="button"
                tabindex="0"
                aria-label={node.id}
                onclick={() => choose(node.id)}
                onkeydown={(e) =>
                    (e.key === 'Enter' || e.key === ' ') && choose(node.id)}
                onpointerenter={() => (hovered = node.id)}
                onpointerleave={() => (hovered = undefined)}
            >
                <title>{type?.absolutePath ?? origin(type)}</title>
                <rect width={W} height={H} rx="4" />
                <text class="name" x="12" y="19">{node.id}</text>
                <text class="meta" x="12" y="35">{origin(type)}</text>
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
