//! The one page: plain HTML and a little JavaScript that calls the JSON API.

pub const INDEX: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Todo · Keratine</title>
<style>
  :root { --ink: #2b303b; --muted: #8a93a6; --accent: #c8803a; --line: #e4e1da; --paper: #fbfaf7; }
  * { box-sizing: border-box; }
  body { margin: 0; font: 16px/1.5 system-ui, -apple-system, "Segoe UI", sans-serif; color: var(--ink); background: var(--paper); }
  main { max-width: 34rem; margin: 4rem auto; padding: 0 1.25rem; }
  h1 { font-size: 1.6rem; margin: 0 0 .25rem; letter-spacing: -.01em; }
  p.lead { margin: 0 0 2rem; color: var(--muted); }
  form { display: flex; gap: .5rem; margin-bottom: 1.5rem; }
  input[type=text] { flex: 1; padding: .65rem .8rem; border: 1px solid var(--line); border-radius: .5rem; font: inherit; background: #fff; }
  input[type=text]:focus { outline: 2px solid var(--accent); outline-offset: -1px; border-color: transparent; }
  button { padding: .65rem 1rem; border: 0; border-radius: .5rem; font: inherit; cursor: pointer; background: var(--ink); color: #fff; }
  ul { list-style: none; margin: 0; padding: 0; border-top: 1px solid var(--line); }
  li { display: flex; align-items: center; gap: .75rem; padding: .7rem .2rem; border-bottom: 1px solid var(--line); }
  li.done span { color: var(--muted); text-decoration: line-through; }
  li span { flex: 1; overflow-wrap: anywhere; }
  li button { background: none; color: var(--muted); padding: .2rem .5rem; }
  li button:hover { color: #b3412e; }
  input[type=checkbox] { width: 1.1rem; height: 1.1rem; accent-color: var(--accent); }
  .empty { color: var(--muted); padding: 1rem .2rem; }
  .error { color: #b3412e; min-height: 1.5rem; }
</style>
</head>
<body>
<main>
  <h1>Todo</h1>
  <p class="lead">Served by Keratine, a web framework written in Rattle.</p>
  <form id="add">
    <input id="title" type="text" placeholder="What needs doing?" maxlength="200" autocomplete="off" required>
    <button type="submit">Add</button>
  </form>
  <div class="error" id="error" role="alert"></div>
  <ul id="list"></ul>
</main>
<script>
const list = document.getElementById('list');
const error = document.getElementById('error');

async function call(method, path, body) {
  const response = await fetch(path, {
    method,
    headers: { 'Content-Type': 'application/json', 'Accept': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!response.ok) {
    const problem = await response.json().catch(() => ({ error: response.statusText }));
    throw new Error(problem.error);
  }
  return response.status === 204 ? null : response.json();
}

function row(todo) {
  const item = document.createElement('li');
  item.className = todo.done ? 'done' : '';
  const box = document.createElement('input');
  box.type = 'checkbox';
  box.checked = todo.done;
  box.setAttribute('aria-label', 'Done');
  box.onchange = () => run(() => call('PATCH', `/api/todos/${todo.id}`, { done: box.checked }));
  const title = document.createElement('span');
  title.textContent = todo.title;
  const remove = document.createElement('button');
  remove.textContent = 'Delete';
  remove.onclick = () => run(() => call('DELETE', `/api/todos/${todo.id}`));
  item.append(box, title, remove);
  return item;
}

async function refresh() {
  const todos = await call('GET', '/api/todos');
  list.replaceChildren(...todos.map(row));
  if (todos.length === 0) {
    const empty = document.createElement('li');
    empty.className = 'empty';
    empty.textContent = 'Nothing to do.';
    list.append(empty);
  }
}

async function run(action) {
  try {
    error.textContent = '';
    await action();
    await refresh();
  } catch (problem) {
    error.textContent = problem.message;
  }
}

document.getElementById('add').onsubmit = (event) => {
  event.preventDefault();
  const input = document.getElementById('title');
  run(async () => {
    await call('POST', '/api/todos', { title: input.value });
    input.value = '';
  });
};

run(async () => {});
</script>
</body>
</html>
"#;
