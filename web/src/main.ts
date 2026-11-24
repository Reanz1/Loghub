import { mount } from 'svelte';
import App from './App.svelte';
import { appearance } from './lib/stores/appearance.svelte';
import './styles/tokens.css';
import './styles/app/frame.css';
import './styles/app/board.css';
import './styles/app/sheet.css';
import './styles/app/api.css';
import './styles/app/small.css';
import './styles/papercraft/theme.css';
import './styles/papercraft/board.css';
import './styles/papercraft/sheet.css';
import './styles/papercraft/api.css';
import './styles/papercraft/small.css';
import './styles/minimal.css';

// Style and motion from this browser's last visit, before the first paint.
appearance.apply();
mount(App, { target: document.getElementById('app')! });
