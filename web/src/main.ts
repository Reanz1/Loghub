import { mount } from 'svelte';
import App from './App.svelte';
import { appearance } from './lib/stores/appearance.svelte';
import './styles/tokens.css';
import './app.css';
import './styles/papercraft.css';
import './styles/minimal.css';

// Style and motion from this browser's last visit, before the first paint.
appearance.apply();
mount(App, { target: document.getElementById('app')! });
