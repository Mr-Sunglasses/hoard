import { mount } from "svelte";
import "./css/theme.css";
import "./css/base.css";
import "./css/components.css";
import "./css/views.css";
import App from "./App.svelte";

mount(App, { target: document.getElementById("app")! });
