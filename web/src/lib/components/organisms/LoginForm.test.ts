import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import LoginForm from './LoginForm.svelte';

const onSubmit = () => {};

describe('LoginForm', () => {
	it('shows the lockout countdown instead of the error', () => {
		const { body } = render(LoginForm, { props: { busy: false, error: 'bad', retryIn: 7, onSubmit } });
		expect(body).toContain('Try again in 7 s');
		expect(body).not.toContain('>bad<');
	});

	it('shows the error when not locked out', () => {
		const { body } = render(LoginForm, {
			props: { busy: false, error: 'Invalid username or password.', retryIn: 0, onSubmit }
		});
		expect(body).toContain('Invalid username or password.');
	});
});
