<script lang="ts">
	// A catalog template's logo (an SVG bundled in the binary and served by the
	// Control Plane). Decorative: the template's name is always shown next to it.

	interface Props {
		src: string;
		/** Rendered size in pixels. */
		size?: number;
	}

	let { src, size = 40 }: Props = $props();
</script>

<img class="logo" {src} alt="" width={size} height={size} loading="lazy" decoding="async" />

<style>
	.logo {
		flex: none;
		border-radius: 22%;
		display: block;
	}
</style>
