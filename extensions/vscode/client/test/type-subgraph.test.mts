import assert from 'node:assert/strict';
import { test } from 'node:test';
import { typeSubgraph } from '../src/webview/types/subgraph.ts';

const edges = [
    ['Page', 'User'],
    ['User', 'Id'],
    ['User', 'string'],
    ['Admin', 'User'],
    ['Order', 'Id'],
    ['Id', 'string'],
].map(([dependent, dependency]) => ({ dependent, dependency }));

const sorted = (names: Set<string>) => [...names].sort();

test('a root keeps its transitive dependents and dependencies but not siblings', () => {
    const result = typeSubgraph(['User'], edges);

    assert.deepEqual(sorted(result.dependents), ['Admin', 'Page', 'User']);
    assert.deepEqual(sorted(result.dependencies), ['Id', 'User', 'string']);
    assert.ok(!result.edges.some((e) => e.dependent === 'Order'));
});

test('multiple roots combine and excluded types are skipped', () => {
    const result = typeSubgraph(['User', 'Order'], edges, (name) => name !== 'string');

    assert.deepEqual(sorted(result.dependencies), ['Id', 'Order', 'User']);
    assert.ok(result.edges.every((e) => e.dependency !== 'string'));
});

test('hiding a type drops what is only reachable through hidden types', () => {
    assert.deepEqual(
        sorted(typeSubgraph(['Page'], edges, (name) => name !== 'User').dependencies),
        ['Page'],
    );
    // `string` is also used directly by `User`, so it survives hiding `Id`.
    const result = typeSubgraph(['User'], edges, (name) => name !== 'Id');
    assert.deepEqual(sorted(result.dependencies), ['User', 'string']);
    assert.ok(result.edges.every((e) => e.dependent !== 'Id' && e.dependency !== 'Id'));
});
