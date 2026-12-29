import { mount } from "svelte";
import "./styles/theme.css";
import App from "./App.svelte";

const target = document.getElementById("app");
if (!target) {
  throw new Error("Mount element #app not found.");
}

mount(App, { target });
