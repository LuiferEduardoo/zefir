import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import ServicePathChooser from './ServicePathChooser.svelte';

describe('ServicePathChooser', () => {
	it('offers the image form, the databases and the whole catalog', () => {
		const { body } = render(ServicePathChooser, { props: { onFromImage: () => {}, onCancel: () => {} } });
		expect(body).toContain('From image');
		expect(body).toContain('href="/catalog?category=database"');
		expect(body).toContain('href="/catalog"');
		expect(body).toContain('new project');
	});
});
