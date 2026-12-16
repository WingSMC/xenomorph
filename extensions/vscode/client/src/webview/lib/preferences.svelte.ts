import type { Orientation } from '../graph/layout';

/** View settings that survive the view being re-created for a new payload. */
export const preferences = $state({
    orientation: 'horizontal' as Orientation,
    sidebar: true,
});
