import type { TypeDependency } from '../../shared/protocol';

export interface TypeSubgraph {
    /** Types that transitively use a root, including the roots. */
    dependents: Set<string>;
    /** Types a root transitively relies on, including the roots. */
    dependencies: Set<string>;
    edges: TypeDependency[];
}

/**
 * Everything that transitively uses a root and everything a root relies on.
 * Types failing `include` are dropped with whatever is only reachable through them.
 */
export function typeSubgraph(
    roots: readonly string[],
    edges: readonly TypeDependency[],
    include: (name: string) => boolean = () => true,
): TypeSubgraph {
    const kept = edges.filter((e) => include(e.dependent) && include(e.dependency));
    const reach = (next: (edge: TypeDependency) => [string, string]) => {
        const seen = new Set(roots);
        const queue = [...roots];
        while (queue.length) {
            const current = queue.pop()!;
            for (const edge of kept) {
                const [from, to] = next(edge);
                if (from === current && !seen.has(to)) {
                    seen.add(to);
                    queue.push(to);
                }
            }
        }
        return seen;
    };
    const dependents = reach((e) => [e.dependency, e.dependent]);
    const dependencies = reach((e) => [e.dependent, e.dependency]);
    return {
        dependents,
        dependencies,
        edges: kept.filter(
            (e) =>
                (dependents.has(e.dependent) && dependents.has(e.dependency)) ||
                (dependencies.has(e.dependent) && dependencies.has(e.dependency)),
        ),
    };
}
