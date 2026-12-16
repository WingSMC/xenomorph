import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
    defaultLayoutOptions,
    layoutGraph,
    orientedLayout,
    ringRadii,
} from '../src/webview/graph/layout.ts';

const columns = (ids: string[], links: [string, string][]) => {
    const layout = layoutGraph(
        ids,
        links.map(([from, to]) => ({ from, to })),
    );
    return Object.fromEntries(layout.nodes.map((node) => [node.id, node.column]));
};

test('modules that are only imported share the rightmost column', () => {
    // app imports everything; core and util are imported but import nothing.
    const result = columns(
        ['app', 'api', 'models', 'core', 'util'],
        [
            ['app', 'api'],
            ['app', 'models'],
            ['app', 'core'],
            ['app', 'util'],
            ['api', 'models'],
            ['models', 'core'],
            ['api', 'util'],
        ],
    );
    assert.deepEqual(result, { app: 0, api: 1, models: 2, core: 3, util: 3 });
});

test('every importer is left of the modules it imports, even in cycles', () => {
    const links: [string, string][] = [
        ['a', 'b'],
        ['b', 'c'],
        ['c', 'a'],
        ['c', 'd'],
    ];
    const layout = layoutGraph(
        ['a', 'b', 'c', 'd'],
        links.map(([from, to]) => ({ from, to })),
    );
    const column = new Map(layout.nodes.map((n) => [n.id, n.column]));
    const cyclic = layout.edges.filter((edge) => edge.cyclic);
    assert.equal(cyclic.length, 1);
    for (const edge of layout.edges) {
        const forward = column.get(edge.from)! < column.get(edge.to)!;
        assert.equal(forward, !edge.cyclic, `${edge.from} -> ${edge.to}`);
    }
});

test('long edges are routed around intermediate columns without overlapping nodes', () => {
    const layout = layoutGraph(
        ['a', 'b', 'c', 'd'],
        [
            { from: 'a', to: 'b' },
            { from: 'b', to: 'c' },
            { from: 'c', to: 'd' },
            { from: 'a', to: 'd' },
        ],
    );
    const long = layout.edges.find((e) => e.from === 'a' && e.to === 'd')!;
    // Start, two points per crossed column, end.
    assert.equal(long.points.length, 6);
    for (const node of layout.nodes.filter((n) => n.id === 'b' || n.id === 'c')) {
        const passing = long.points.filter((p) => Math.abs(p.x - node.x) <= 100);
        for (const point of passing) {
            assert.ok(Math.abs(point.y - node.y) >= 30, `edge crosses ${node.id}`);
        }
    }
});

test('barycenter ordering removes avoidable crossings', () => {
    // Alphabetical order would cross: a1 -> z, a2 -> b.
    const layout = layoutGraph(
        ['root', 'a1', 'a2', 'b', 'z'],
        [
            { from: 'root', to: 'a1' },
            { from: 'root', to: 'a2' },
            { from: 'a1', to: 'z' },
            { from: 'a2', to: 'b' },
        ],
    );
    const y = new Map(layout.nodes.map((n) => [n.id, n.y]));
    assert.equal(y.get('a1')! < y.get('a2')!, y.get('z')! < y.get('b')!);
});

test('handles empty graphs and ignores unknown or duplicate edges', () => {
    assert.deepEqual(layoutGraph([], []), { nodes: [], edges: [], width: 0, height: 0 });
    const layout = layoutGraph(
        ['a', 'b'],
        [
            { from: 'a', to: 'b' },
            { from: 'a', to: 'b' },
            { from: 'a', to: 'missing' },
            { from: 'a', to: 'a' },
        ],
    );
    assert.equal(layout.edges.length, 1);
});

test('wide nodes widen their column and edges touch the node edges', () => {
    const widths: Record<string, number> = { b: 500 };
    const options = { ...defaultLayoutOptions, widthOf: (id: string) => widths[id] ?? 200 };
    const layout = layoutGraph(
        ['a', 'b', 'c', 'd'],
        [
            { from: 'a', to: 'b' },
            { from: 'a', to: 'c' },
            { from: 'b', to: 'd' },
            { from: 'c', to: 'd' },
        ],
        options,
    );
    const x = new Map(layout.nodes.map((n) => [n.id, n.x]));
    const gap = defaultLayoutOptions.columnGap;
    // Column 1 is 500 wide; `c` shares its centre with `b`.
    assert.equal(x.get('b'), x.get('c'));
    assert.equal(x.get('b')! - x.get('a')!, 100 + gap + 250);
    assert.equal(x.get('d')! - x.get('b')!, 250 + gap + 100);
    assert.equal(layout.width, 200 + gap + 500 + gap + 200);
    for (const edge of layout.edges) {
        assert.equal(edge.points[0].x, x.get(edge.from)! + options.widthOf(edge.from) / 2);
        assert.equal(edge.points.at(-1)!.x, x.get(edge.to)! - options.widthOf(edge.to) / 2);
    }
    const radial = orientedLayout(['a', 'b', 'c', 'd'], [{ from: 'a', to: 'b' }], options, 'radial');
    assert.equal(radial.nodes.length, 4);
});

const chain = {
    ids: ['root', 'a', 'b', 'c', 'leaf'],
    links: [
        { from: 'root', to: 'a' },
        { from: 'root', to: 'b' },
        { from: 'root', to: 'c' },
        { from: 'a', to: 'leaf' },
        { from: 'root', to: 'leaf' },
    ],
};

const overlaps = (layout: ReturnType<typeof layoutGraph>, w: number, h: number) =>
    layout.nodes.some((a, i) =>
        layout.nodes
            .slice(i + 1)
            .some((b) => Math.abs(a.x - b.x) < w && Math.abs(a.y - b.y) < h),
    );

test('vertical layouts put importers above the modules they import', () => {
    const layout = orientedLayout(chain.ids, chain.links, undefined, 'vertical');
    const y = new Map(layout.nodes.map((n) => [n.id, n.y]));
    for (const { from, to } of chain.links) {
        assert.ok(y.get(from)! < y.get(to)!, `${from} -> ${to}`);
    }
    // Edges leave the bottom of a node and enter the top of the next one.
    const edge = layout.edges.find((e) => e.from === 'root' && e.to === 'a')!;
    assert.equal(edge.points[0].y, y.get('root')! + 30);
    assert.equal(edge.points.at(-1)!.y, y.get('a')! - 30);
    assert.ok(!overlaps(layout, 200, 60));
});

test('radial layouts centre a single root and keep nodes and edges in bounds', () => {
    const layout = orientedLayout(chain.ids, chain.links, undefined, 'radial');
    const root = layout.nodes.find((n) => n.id === 'root')!;
    const distance = new Map(
        layout.nodes.map((n) => [n.id, Math.hypot(n.x - root.x, n.y - root.y)]),
    );
    assert.equal(root.x, layout.width / 2);
    assert.equal(root.y, layout.height / 2);
    // Even `leaf` has a direct link, so it belongs on the first ring.
    assert.ok(distance.get('a')! > 0);
    for (const sink of ['b', 'c', 'leaf']) {
        assert.ok(Math.abs(distance.get(sink)! - distance.get('a')!) < 1e-6);
    }
    assert.ok(!overlaps(layout, 200, 60));
    for (const point of layout.edges.flatMap((e) => e.points)) {
        assert.ok(point.x >= -1e-6 && point.x <= layout.width + 1e-6);
        assert.ok(point.y >= -1e-6 && point.y <= layout.height + 1e-6);
    }
});

test('radial distance starts at selected types and follows links in both directions', () => {
    const layout = orientedLayout(
        ['Page', 'User', 'Id', 'string', 'Order'],
        [
            { from: 'Page', to: 'User' },
            { from: 'User', to: 'Id' },
            { from: 'Order', to: 'Id' },
            { from: 'Id', to: 'string' },
        ],
        { ...defaultLayoutOptions, radialRoots: ['User', 'Order'] },
        'radial',
    );
    assert.deepEqual(layout.nodes.map((n) => n.column), [1, 0, 1, 2, 0]);
    const [page, user, id, str, order] = layout.nodes.map((n) =>
        Math.hypot(n.x - layout.width / 2, n.y - layout.height / 2),
    );
    assert.ok(user > 0 && Math.abs(user - order) < 1e-6);
    assert.ok(page > user && Math.abs(page - id) < 1e-6 && str > id);
    assert.ok(!overlaps(layout, 200, 60));
});

test('radial branches group interleaved names by connectivity', () => {
    const layout = orientedLayout(
        ['root', 'left', 'right', 'a', 'b', 'c', 'd'],
        [
            { from: 'root', to: 'left' }, { from: 'root', to: 'right' },
            { from: 'left', to: 'a' }, { from: 'right', to: 'b' },
            { from: 'left', to: 'c' }, { from: 'right', to: 'd' },
        ],
        undefined, 'radial',
    );
    const [, left, right, a, b, c, d] = layout.nodes;
    const distance = (p: typeof a, q: typeof a) => Math.hypot(p.x - q.x, p.y - q.y);
    for (const n of [a, c]) assert.ok(distance(n, left) < distance(n, right));
    for (const n of [b, d]) assert.ok(distance(n, right) < distance(n, left));
});

test('an uneven radial fan spreads to both sides of its parent', () => {
    const leaves = ['a', 'b', 'c', 'd', 'e'];
    const layout = orientedLayout(
        ['root', 'parent', 'other', ...leaves],
        [
            { from: 'root', to: 'other' },
            { from: 'root', to: 'parent' },
            ...leaves.map((to) => ({ from: 'parent', to })),
        ],
        undefined, 'radial',
    );
    const [root, parent, , ...children] = layout.nodes;
    assert.ok(Math.abs(parent.y - root.y) < 1e-6);
    assert.ok(children.some((n) => n.y < root.y - 1));
    assert.ok(children.some((n) => n.y > root.y + 1));
    assert.ok(!overlaps(layout, 200, 60));
});

test('radial cycles and isolated nodes retain finite, non-overlapping positions', () => {
    const layout = orientedLayout(
        ['a', 'b', 'c', 'isolated'],
        [
            { from: 'a', to: 'b' }, { from: 'b', to: 'c' }, { from: 'c', to: 'a' },
            { from: 'a', to: 'b' }, { from: 'a', to: 'missing' },
        ],
        undefined, 'radial',
    );
    assert.equal(layout.edges.length, 3);
    assert.equal(layout.edges.filter((e) => e.cyclic).length, 1);
    assert.ok(layout.edges.some((e) => e.points.length > 2));
    assert.ok(layout.edges.flatMap((e) => e.points).every((p) => Number.isFinite(p.x + p.y)));
    assert.ok(!overlaps(layout, 200, 60));
});

test('ring radii grow outwards and separate neighbours on each ring', () => {
    const quarter = Math.PI / 2;
    const radii = ringRadii([[0], [0, quarter, 2 * quarter, 3 * quarter], [0]], 100, 50);
    assert.equal(radii[0], 0);
    assert.ok(radii[1] * quarter >= 100);
    assert.equal(radii[2], radii[1] + 50);
});
