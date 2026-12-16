// Layered layout for directed graphs (Sugiyama-style), oriented left to right.
//
// 1. Cycles are broken by reversing DFS back edges.
// 2. Each node is ranked by the longest path to a sink. Nodes without outgoing
//    edges (modules that are only imported) end up in the rightmost column;
//    every importer sits strictly left of everything it imports.
// 3. Edges spanning several columns get a dummy node per crossed column so they
//    can be routed around nodes and take part in crossing reduction.
// 4. Columns are reordered with alternating barycenter sweeps, keeping the
//    order with the fewest crossings.
// 5. Vertical positions are relaxed towards the neighbours' average while
//    keeping the column order and minimum spacing.
//
// `orientedLayout` mirrors this for vertical views. Radial views use graph distance instead.

import { curveBumpX, curveBumpY, curveCatmullRom, line } from 'd3-shape';

export type Orientation = 'horizontal' | 'vertical' | 'radial';

export const orientations: readonly { value: Orientation; label: string }[] = [
    { value: 'horizontal', label: 'Horizontal' },
    { value: 'vertical', label: 'Vertical' },
    { value: 'radial', label: 'Radial' },
];

export interface LayoutOptions {
    /** Default node size; `widthOf`/`heightOf` override it per node. */
    nodeWidth: number;
    nodeHeight: number;
    columnGap: number;
    rowGap: number;
    /** Vertical space reserved for an edge passing through a column. */
    edgeGap: number;
    widthOf?: (id: string) => number;
    heightOf?: (id: string) => number;
    /** Anchors for radial distance; defaults to nodes with no incoming edges. */
    radialRoots?: readonly string[];
}

export interface Point {
    x: number;
    y: number;
}

export interface PlacedNode {
    id: string;
    column: number;
    /** Centre of the node. */
    x: number;
    y: number;
}

export interface PlacedEdge {
    from: string;
    to: string;
    /** Route from `from` to `to`, ordered along the edge direction. */
    points: Point[];
    /** The edge closes a cycle and therefore points right to left. */
    cyclic: boolean;
}

export interface GraphLayout {
    nodes: PlacedNode[];
    edges: PlacedEdge[];
    width: number;
    height: number;
}

export const defaultLayoutOptions: LayoutOptions = {
    nodeWidth: 200,
    nodeHeight: 60,
    columnGap: 120,
    rowGap: 24,
    edgeGap: 14,
};

const ORDERING_SWEEPS = 24;
const RELAXATION_SWEEPS = 12;

interface Vertex {
    /** Index into the real node list, or -1 for edge dummies. */
    node: number;
    column: number;
    up: number[];
    down: number[];
    y: number;
}

export function layoutGraph(
    ids: readonly string[],
    links: readonly { from: string; to: string }[],
    options: LayoutOptions = defaultLayoutOptions,
): GraphLayout {
    const index = new Map(ids.map((id, i) => [id, i]));
    const edges = uniqueEdges(links, index);
    const reversed = backEdges(ids.length, edges);
    const acyclic = edges.map(([from, to], i) =>
        reversed.has(i) ? [to, from] : [from, to],
    );
    const columns = assignColumns(ids.length, acyclic);

    // Real nodes keep their index; dummies are appended after them.
    const vertices: Vertex[] = columns.map((column, node) => ({
        node,
        column,
        up: [],
        down: [],
        y: 0,
    }));
    const chains = acyclic.map(([from, to]) => {
        const chain = [from];
        for (let column = columns[from] + 1; column < columns[to]; column++) {
            chain.push(vertices.length);
            vertices.push({ node: -1, column, up: [], down: [], y: 0 });
        }
        chain.push(to);
        for (let i = 1; i < chain.length; i++) {
            vertices[chain[i - 1]].down.push(chain[i]);
            vertices[chain[i]].up.push(chain[i - 1]);
        }
        return chain;
    });

    const layers = orderLayers(vertices, ids);
    const widths = ids.map((id) => options.widthOf?.(id) ?? options.nodeWidth);
    const heights = ids.map((id) => options.heightOf?.(id) ?? options.nodeHeight);
    const height = assignY(vertices, layers, heights, options);

    // Each column is as wide as its widest node.
    const columnCount = Math.max(0, ...columns) + 1;
    const columnWidths = new Array<number>(columnCount).fill(0);
    columns.forEach((column, i) => {
        columnWidths[column] = Math.max(columnWidths[column], widths[i]);
    });
    const lefts: number[] = [];
    columnWidths.reduce((left, width, column) => {
        lefts[column] = left;
        return left + width + options.columnGap;
    }, 0);
    const xOf = (column: number) => lefts[column] + columnWidths[column] / 2;

    const nodes = ids.map((id, i) => ({
        id,
        column: columns[i],
        x: xOf(columns[i]),
        y: vertices[i].y,
    }));
    const placedEdges = edges.map(([from, to], i) => {
        const chain = chains[i];
        const points: Point[] = [];
        chain.forEach((vertex, position) => {
            const { node, column, y } = vertices[vertex];
            const x = xOf(column);
            if (position === 0) {
                points.push({ x: x + widths[node] / 2, y });
            } else if (position === chain.length - 1) {
                points.push({ x: x - widths[node] / 2, y });
            } else {
                // Dummies span the column width so edges run straight past nodes.
                const half = columnWidths[column] / 2;
                points.push({ x: x - half, y }, { x: x + half, y });
            }
        });
        if (reversed.has(i)) {
            points.reverse();
        }
        return { from: ids[from], to: ids[to], points, cyclic: reversed.has(i) };
    });

    return {
        nodes,
        edges: placedEdges,
        width: ids.length ? lefts[columnCount - 1] + columnWidths[columnCount - 1] : 0,
        height,
    };
}

/** SVG path generator for `GraphLayout` edges in the given orientation. */
export function edgePath(orientation: Orientation): (points: Point[]) => string | null {
    const curve =
        orientation === 'horizontal'
            ? curveBumpX
            : orientation === 'vertical'
              ? curveBumpY
              : curveCatmullRom;
    return line<Point>(
        (p) => p.x,
        (p) => p.y,
    ).curve(curve);
}

/**
 * `layoutGraph` with columns running left to right, rows running top to
 * bottom, or a separate distance-based radial layout.
 */
export function orientedLayout(
    ids: readonly string[],
    links: readonly { from: string; to: string }[],
    options: LayoutOptions = defaultLayoutOptions,
    orientation: Orientation = 'horizontal',
): GraphLayout {
    if (orientation === 'vertical') {
        // Lay out with swapped node sizes, then mirror along the diagonal.
        const layout = layoutGraph(ids, links, {
            ...options,
            nodeWidth: options.nodeHeight,
            nodeHeight: options.nodeWidth,
            widthOf: options.heightOf,
            heightOf: options.widthOf,
            columnGap: options.columnGap / 2,
        });
        const swap = (p: Point): Point => ({ x: p.y, y: p.x });
        return {
            nodes: layout.nodes.map((node) => ({ ...node, ...swap(node) })),
            edges: layout.edges.map((edge) => ({ ...edge, points: edge.points.map(swap) })),
            width: layout.height,
            height: layout.width,
        };
    }
    if (orientation === 'radial' && ids.length) {
        const index = new Map(ids.map((id, i) => [id, i]));
        return radial(ids, uniqueEdges(links, index), options);
    }
    return layoutGraph(ids, links, options);
}

/**
 * Radii of concentric rings holding nodes at the given angles. Every ring is
 * at least `step` outside the previous one and far enough out that adjacent
 * nodes are `spacing` apart. A first ring with a single node sits at the centre.
 */
export function ringRadii(
    rings: readonly (readonly number[])[],
    spacing: number,
    step: number,
): number[] {
    const radii: number[] = [];
    let previous = -step;
    for (const angles of rings) {
        const sorted = [...angles].sort((a, b) => a - b);
        let gap = Infinity;
        if (sorted.length > 1) {
            sorted.forEach((angle, i) => {
                const next = sorted[i + 1] ?? sorted[0] + 2 * Math.PI;
                gap = Math.min(gap, Math.max(next - angle, 1e-3));
            });
        }
        previous = Math.max(previous + step, spacing / gap);
        radii.push(previous);
    }
    return radii;
}

function radial(
    ids: readonly string[],
    links: [number, number][],
    options: LayoutOptions,
): GraphLayout {
    const { columnGap, rowGap } = options;
    const widthOf = (id: string) => options.widthOf?.(id) ?? options.nodeWidth;
    const heightOf = (id: string) => options.heightOf?.(id) ?? options.nodeHeight;
    const neighbours = ids.map(() => new Set<number>());
    const incoming = new Set<number>();
    for (const [a, b] of links) {
        neighbours[a].add(b);
        neighbours[b].add(a);
        incoming.add(b);
    }
    // Multi-source BFS in both directions: every edge stays on one ring or
    // joins adjacent rings, even with cycles and shared dependencies.
    const order = ids.map((_, i) => i).sort((a, b) => ids[a].localeCompare(ids[b]));
    const selected = new Set(options.radialRoots);
    let roots = order.filter((i) => selected.has(ids[i]));
    if (!roots.length) roots = order.filter((i) => !incoming.has(i));
    const depth = ids.map(() => -1);
    function visit(seeds: number[]) {
        const queue = [...seeds];
        for (const i of queue) depth[i] = 0;
        for (let k = 0; k < queue.length; k++) {
            const i = queue[k];
            for (const j of neighbours[i]) {
                if (depth[j] !== -1) continue;
                depth[j] = depth[i] + 1;
                queue.push(j);
            }
        }
    }
    visit(roots);
    // Disconnected components, including cycles without a source.
    for (const i of order) if (depth[i] === -1) visit([i]);
    const rings: number[][] = [];
    for (const i of order) (rings[depth[i]] ??= []).push(i);

    // Sweep in both directions so shared children pull their parents together
    // and siblings occupy consecutive slots. Same-ring links pull equally on
    // both endpoints rather than swapping them on each pass.
    const slot = new Float64Array(ids.length);
    const rank = (ring: number[]) => ring.forEach((i, k) => (slot[i] = (k + 0.5) / ring.length));
    rings.forEach(rank);
    const key = new Float64Array(ids.length);
    for (let pass = 0; pass < RELAXATION_SWEEPS; pass++) {
        const outward = pass % 2 === 1;
        for (const ring of outward ? rings : [...rings].reverse()) {
            for (const i of ring) {
                let sum = 0;
                let count = 0;
                for (const j of neighbours[i]) {
                    if (depth[j] === depth[i]) {
                        sum += (slot[i] + slot[j]) / 2;
                    } else if ((depth[j] < depth[i]) === outward) {
                        sum += slot[j];
                    } else continue;
                    count++;
                }
                key[i] = count ? sum / count : slot[i];
            }
            ring.sort((a, b) => key[a] - key[b]);
            rank(ring);
        }
    }

    const tau = 2 * Math.PI;
    const diameter = rings.map((ring) =>
        Math.max(...ring.map((i) => Math.hypot(widthOf(ids[i]), heightOf(ids[i])))),
    );
    const radii: number[] = [];
    rings.forEach((ring, d) => {
        // Use chord distance, not arc length, to separate upright boxes.
        const spacing = diameter[d] + rowGap;
        const minimum = ring.length === 1 ? 0 : spacing / (2 * Math.sin(Math.PI / ring.length));
        const step = d ? radii[d - 1] + (diameter[d - 1] + diameter[d]) / 2 + columnGap : 0;
        radii[d] = Math.max(minimum, step);
        if (!d || !radii[d - 1]) return;

        // Use spare space to align sparse outer branches with their parents.
        const gap = ring.length === 1 ? 0 : Math.asin(spacing / (2 * radii[d])) / Math.PI;
        const targets = ring.map((i) => {
            const parents = [...neighbours[i]].filter((j) => depth[j] < d);
            return parents.reduce((sum, j) => sum + slot[j], 0) / parents.length;
        });
        // Average clockwise and counterclockwise packing to center each fan.
        let next = gap / 2;
        ring.forEach((i, k) => {
            slot[i] = Math.max(next, targets[k]);
            next = slot[i] + gap;
        });
        let previous = 1 - gap / 2;
        for (let k = ring.length - 1; k >= 0; k--) {
            const i = ring[k];
            const reverse = Math.min(previous, targets[k]);
            const limit = 1 - (ring.length - k - 0.5) * gap;
            slot[i] = Math.max((k + 0.5) * gap, Math.min(limit, (slot[i] + reverse) / 2));
            previous = reverse - gap;
        }
    });
    const polar = (r: number, turn: number): Point => ({
        x: r * Math.sin(tau * turn),
        y: -r * Math.cos(tau * turn),
    });
    const nodes = ids.map((id, i) => ({
        id, column: depth[i], ...polar(radii[depth[i]], slot[i]),
    }));
    // Moves the centre of `node` along the line towards `to` until it leaves the box.
    const clip = (node: PlacedNode, to: Point): Point => {
        const dx = to.x - node.x;
        const dy = to.y - node.y;
        const t = Math.min(
            dx ? widthOf(node.id) / 2 / Math.abs(dx) : Infinity,
            dy ? heightOf(node.id) / 2 / Math.abs(dy) : Infinity,
        );
        return t < 1 ? { x: node.x + dx * t, y: node.y + dy * t } : { x: node.x, y: node.y };
    };
    const reversed = backEdges(ids.length, links);
    const edges = links.map(([a, b], index) => {
        const start = nodes[a];
        const end = nodes[b];
        const inner: Point[] = [];
        const d = depth[a];
        if (d === depth[b]) {
            // Follow the shorter arc outside the ring, not across the center.
            const delta = slot[b] - slot[a];
            const turn = delta - Math.round(delta);
            const radius = radii[d] + diameter[d] / 2 + options.edgeGap;
            const steps = Math.ceil(Math.abs(turn) * 24);
            for (let k = 0; k <= steps; k++) {
                inner.push(polar(radius, slot[a] + turn * k / steps));
            }
        }
        const points = [clip(start, inner[0] ?? end), ...inner, clip(end, inner.at(-1) ?? start)];
        return { from: start.id, to: end.id, points, cyclic: reversed.has(index) };
    });

    // Keep the origin centered even for asymmetric branches.
    let cx = 0;
    let cy = 0;
    for (const node of nodes) {
        cx = Math.max(cx, Math.abs(node.x) + widthOf(node.id) / 2);
        cy = Math.max(cy, Math.abs(node.y) + heightOf(node.id) / 2);
    }
    for (const edge of edges) {
        for (const p of edge.points) {
            cx = Math.max(cx, Math.abs(p.x));
            cy = Math.max(cy, Math.abs(p.y));
        }
    }
    const shift = (p: Point) => ({ x: p.x + cx, y: p.y + cy });
    return {
        nodes: nodes.map((node) => ({ ...node, ...shift(node) })),
        edges: edges.map((edge) => ({ ...edge, points: edge.points.map(shift) })),
        width: 2 * cx,
        height: 2 * cy,
    };
}

function uniqueEdges(
    links: readonly { from: string; to: string }[],
    index: Map<string, number>,
): [number, number][] {
    const seen = new Set<string>();
    const result: [number, number][] = [];
    for (const { from, to } of links) {
        const a = index.get(from);
        const b = index.get(to);
        const key = `${a}>${b}`;
        if (a === undefined || b === undefined || a === b || seen.has(key)) {
            continue;
        }
        seen.add(key);
        result.push([a, b]);
    }
    return result;
}

/** Returns the indices of edges that close a cycle in a DFS. */
function backEdges(count: number, edges: [number, number][]): Set<number> {
    const outgoing: number[][] = Array.from({ length: count }, () => []);
    edges.forEach(([from], i) => outgoing[from].push(i));

    const state = new Uint8Array(count); // 0 = new, 1 = on stack, 2 = done
    const result = new Set<number>();
    for (let root = 0; root < count; root++) {
        if (state[root] !== 0) {
            continue;
        }
        // Iterative DFS: each frame is [node, next outgoing edge position].
        const stack: [number, number][] = [[root, 0]];
        state[root] = 1;
        while (stack.length) {
            const frame = stack[stack.length - 1];
            const [node, position] = frame;
            if (position === outgoing[node].length) {
                state[node] = 2;
                stack.pop();
                continue;
            }
            frame[1]++;
            const edge = outgoing[node][position];
            const next = edges[edge][1];
            if (state[next] === 1) {
                result.add(edge);
            } else if (state[next] === 0) {
                state[next] = 1;
                stack.push([next, 0]);
            }
        }
    }
    return result;
}

/**
 * Column of each node: sinks go to the last column and every other node is
 * placed one column left of its leftmost dependency. Nodes without any edges
 * are put in the first column next to the other roots.
 */
function assignColumns(count: number, edges: number[][]): number[] {
    const outgoing: number[][] = Array.from({ length: count }, () => []);
    const incoming = new Array<number>(count).fill(0);
    for (const [from, to] of edges) {
        outgoing[from].push(to);
        incoming[to]++;
    }

    // Distance to the farthest sink, computed in reverse topological order.
    const rank = new Array<number>(count).fill(0);
    const pending = outgoing.map((targets) => targets.length);
    const incomingOf: number[][] = Array.from({ length: count }, () => []);
    for (const [from, to] of edges) {
        incomingOf[to].push(from);
    }
    const queue = pending.flatMap((n, node) => (n === 0 ? [node] : []));
    while (queue.length) {
        const node = queue.shift()!;
        for (const source of incomingOf[node]) {
            rank[source] = Math.max(rank[source], rank[node] + 1);
            if (--pending[source] === 0) {
                queue.push(source);
            }
        }
    }

    const maxRank = Math.max(0, ...rank);
    return rank.map((r, node) =>
        outgoing[node].length === 0 && incoming[node] === 0 ? 0 : maxRank - r,
    );
}

function orderLayers(vertices: Vertex[], ids: readonly string[]): number[][] {
    const layers: number[][] = [];
    vertices.forEach((vertex, i) => (layers[vertex.column] ??= []).push(i));
    for (let c = 0; c < layers.length; c++) {
        layers[c] ??= [];
    }
    // Sorting by path keeps sibling modules together as a starting point.
    const name = (v: number) => (vertices[v].node >= 0 ? ids[vertices[v].node] : '');
    for (const layer of layers) {
        layer.sort((a, b) => name(a).localeCompare(name(b)));
    }

    let best = layers.map((layer) => [...layer]);
    let bestCrossings = crossings(vertices, layers);
    for (let sweep = 0; sweep < ORDERING_SWEEPS && bestCrossings > 0; sweep++) {
        const forward = sweep % 2 === 0;
        const range = forward
            ? layers.keys()
            : [...layers.keys()].reverse().values();
        for (const c of range) {
            const reference = forward ? layers[c - 1] : layers[c + 1];
            if (!reference) {
                continue;
            }
            const position = new Map(reference.map((v, i) => [v, i]));
            const own = new Map(layers[c].map((v, i) => [v, i]));
            const key = new Map(
                layers[c].map((v) => {
                    const neighbours = forward ? vertices[v].up : vertices[v].down;
                    if (neighbours.length === 0) {
                        // Unconnected on this side: keep its relative position.
                        return [v, (own.get(v)! / layers[c].length) * reference.length];
                    }
                    const sum = neighbours.reduce((s, n) => s + position.get(n)!, 0);
                    return [v, sum / neighbours.length];
                }),
            );
            layers[c].sort((a, b) => key.get(a)! - key.get(b)!);
        }
        const count = crossings(vertices, layers);
        if (count < bestCrossings) {
            bestCrossings = count;
            best = layers.map((layer) => [...layer]);
        }
    }
    return best;
}

function crossings(vertices: Vertex[], layers: number[][]): number {
    let total = 0;
    for (let c = 0; c + 1 < layers.length; c++) {
        const position = new Map(layers[c + 1].map((v, i) => [v, i]));
        const segments: [number, number][] = [];
        layers[c].forEach((v, i) => {
            for (const target of vertices[v].down) {
                segments.push([i, position.get(target)!]);
            }
        });
        for (let a = 0; a < segments.length; a++) {
            for (let b = a + 1; b < segments.length; b++) {
                const [a1, a2] = segments[a];
                const [b1, b2] = segments[b];
                if ((a1 - b1) * (a2 - b2) < 0) {
                    total++;
                }
            }
        }
    }
    return total;
}

/** Sets `vertex.y` for every vertex and returns the total height. */
function assignY(
    vertices: Vertex[],
    layers: number[][],
    heights: readonly number[],
    options: LayoutOptions,
): number {
    const extent = (v: number) =>
        vertices[v].node >= 0 ? heights[vertices[v].node] : options.edgeGap;
    // Minimum distance between the centres of two vertices stacked in a column.
    const gap = (a: number, b: number) =>
        (extent(a) + extent(b)) / 2 +
        (vertices[a].node >= 0 && vertices[b].node >= 0 ? options.rowGap : 0);

    const tallest = Math.max(
        0,
        ...layers.map((layer) =>
            layer.reduce((sum, v, i) => sum + (i ? gap(layer[i - 1], v) : 0), 0),
        ),
    );
    for (const layer of layers) {
        let y = 0;
        layer.forEach((v, i) => {
            y += i ? gap(layer[i - 1], v) : 0;
            vertices[v].y = y;
        });
        const offset = (tallest - y) / 2;
        layer.forEach((v) => (vertices[v].y += offset));
    }

    for (let sweep = 0; sweep < RELAXATION_SWEEPS; sweep++) {
        const order = sweep % 2 === 0 ? layers : [...layers].reverse();
        for (const layer of order) {
            const desired = layer.map((v) => {
                const { up, down, y } = vertices[v];
                const neighbours = [...up, ...down];
                return neighbours.length
                    ? neighbours.reduce((s, n) => s + vertices[n].y, 0) / neighbours.length
                    : y;
            });
            // Closest positions to `desired` that respect order and spacing:
            // the mean of a top-down and a bottom-up packing.
            const down = [...desired];
            for (let i = 1; i < layer.length; i++) {
                down[i] = Math.max(down[i], down[i - 1] + gap(layer[i - 1], layer[i]));
            }
            const up = [...desired];
            for (let i = layer.length - 2; i >= 0; i--) {
                up[i] = Math.min(up[i], up[i + 1] - gap(layer[i], layer[i + 1]));
            }
            layer.forEach((v, i) => (vertices[v].y = (down[i] + up[i]) / 2));
        }
    }

    let top = Infinity;
    let bottom = -Infinity;
    for (const layer of layers) {
        for (const v of layer) {
            top = Math.min(top, vertices[v].y - extent(v) / 2);
            bottom = Math.max(bottom, vertices[v].y + extent(v) / 2);
        }
    }
    if (top === Infinity) {
        return 0;
    }
    for (const vertex of vertices) {
        vertex.y -= top;
    }
    return bottom - top;
}
