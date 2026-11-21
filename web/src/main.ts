import { mount } from 'svelte';
import App from './App.svelte';
import './styles/tokens.css';
import './app.css';
import './styles/papercraft.css';
import './styles/minimal.css';

mount(App, { target: document.getElementById('app')! });
