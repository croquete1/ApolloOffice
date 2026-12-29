(() => {
  const A = window.AO, { get, post, esc, $ } = A;
  const dr = $("dr"), T = $("drT"), B = $("drB");
  let cur = "", cfg = null, ck = null, jid = 0;

  const show = (t, k) => { cur = k; T.textContent = t; dr.hidden = false; };
  const hide = () => { dr.hidden = true; cur = ""; jid = 0; };
  $("drX").onclick = hide;
  dr.onclick = (e) => { if (e.target === dr) hide(); };
  document.addEventListener("keydown", (e) => { if (e.key === "Escape" && !dr.hidden) hide(); });

  const yes = (v) => v === 1 || v === true;
  const tg = (n, v, l) => `<label class="ck"><input type="checkbox" name="${n}" ${yes(v) ? "checked" : ""}> ${l}</label>`;
  const fv = (f) => {
    const o = {};
    for (const e of f.querySelectorAll("[name]")) o[e.name] = e.type === "checkbox" ? e.checked : e.type === "number" ? Number(e.value) : e.value;
    return o;
  };
  const usd = (v) => v == null ? "–" : "$" + (v > 0 && v < 0.01 ? v.toFixed(4) : v.toFixed(2));
  A.usd = usd;
  const busy = (b, on, t) => { b.disabled = on; if (t) b.textContent = t; };


  const tok = (s) => s.match(/\s+|\w+|[^\w\s]/g) || [];
  const wd = (a, b) => {
    const x = tok(a), y = tok(b), n = x.length, m = y.length;
    if (n * m > 40000 || !n || !m) return [esc(a), esc(b)];
    const L = Array.from({ length: n + 1 }, () => new Uint16Array(m + 1));
    for (let i = n - 1; i >= 0; i--) for (let j = m - 1; j >= 0; j--) L[i][j] = x[i] === y[j] ? L[i + 1][j + 1] + 1 : Math.max(L[i + 1][j], L[i][j + 1]);
    if (L[0][0] * 2 < Math.max(n, m)) return [esc(a), esc(b)];
    let i = 0, j = 0, A = "", B = "";
    while (i < n || j < m) {
      if (i < n && j < m && x[i] === y[j]) { A += esc(x[i]); B += esc(y[j]); i++; j++; }
      else if (j < m && (i >= n || L[i][j + 1] >= L[i + 1][j])) { B += `<mark>${esc(y[j])}</mark>`; j++; }
      else { A += `<mark>${esc(x[i])}</mark>`; i++; }
    }
    return [A.replace(/<\/mark><mark>/g, ""), B.replace(/<\/mark><mark>/g, "")];
  };
  const pf = (d) => {
    const fs = [];
    let f = null, o = 0, n = 0, D = [], P = [];
    const fl = () => {
      const k = Math.min(D.length, P.length);
      for (let i = 0; i < Math.max(D.length, P.length); i++) {
        if (i < k) { const [a, b] = wd(D[i][1], P[i][1]); f.r.push({ t: "p", o: D[i][0], n: P[i][0], a, b }); }
        else if (i < D.length) f.r.push({ t: "d", o: D[i][0], a: esc(D[i][1]) });
        else f.r.push({ t: "a", n: P[i][0], b: esc(P[i][1]) });
      }
      D = []; P = [];
    };
    const ls = (d || "").split("\n");
    if (ls.length && ls[ls.length - 1] === "") ls.pop();
    for (const l of ls) {
      if (l.startsWith("diff --git")) { if (f) fl(); f = { nm: l.replace(/^diff --git a\/(.*) b\/.*$/, "$1"), r: [], ad: 0, rm: 0 }; fs.push(f); continue; }
      if (!f) { f = { nm: "", r: [], ad: 0, rm: 0 }; fs.push(f); }
      if (l.startsWith("@@")) { fl(); const m = l.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)/); o = m ? +m[1] : 0; n = m ? +m[2] : 0; f.r.push({ t: "h", s: esc(l) }); continue; }
      if (/^(index |--- |\+\+\+ |new file|deleted file|similarity|rename |old mode|new mode|Binary)/.test(l) && !f.r.length) { if (l.startsWith("+++ ") && !f.nm) f.nm = l.slice(6); continue; }
      if (l.startsWith("-")) { D.push([o++, l.slice(1)]); f.rm++; continue; }
      if (l.startsWith("+")) { P.push([n++, l.slice(1)]); f.ad++; continue; }
      fl();
      if (l.startsWith("\\")) continue;
      if (!f.r.length && !l) continue;
      f.r.push({ t: "c", o: o++, n: n++, s: esc(l.slice(1)) });
    }
    if (f) fl();
    return fs.filter((x) => x.r.length || x.nm);
  };
  let dm = "u";
  try { dm = localStorage.getItem("ao.dm") || "u"; } catch {}
  let ldf = "";
  const dview = (d) => {
    ldf = d || "";
    const fs = pf(d);
    if (!fs.length) return `<div class="dv"><div class="empty">no diff</div></div>`;
    const ln = (x) => `<td class="ln">${x ?? ""}</td>`;
    const U = (r) => r.t === "h" ? `<tr class="hh"><td colspan="3">${r.s}</td></tr>` : r.t === "c" ? `<tr>${ln(r.o)}${ln(r.n)}<td class="cd"> ${r.s}</td></tr>` : (r.t === "p" || r.t === "d" ? `<tr class="rm">${ln(r.o)}${ln()}<td class="cd">-${r.a}</td></tr>` : "") + (r.t === "p" || r.t === "a" ? `<tr class="ad">${ln()}${ln(r.n)}<td class="cd">+${r.b}</td></tr>` : "");
    const Sp = (r) => r.t === "h" ? `<tr class="hh"><td colspan="4">${r.s}</td></tr>` : r.t === "c" ? `<tr>${ln(r.o)}<td class="cd">${r.s}</td>${ln(r.n)}<td class="cd">${r.s}</td></tr>` : `<tr>${r.t === "a" ? `${ln()}<td class="cd e"></td>` : `${ln(r.o)}<td class="cd rm">${r.a}</td>`}${r.t === "d" ? `${ln()}<td class="cd e"></td>` : `${ln(r.n)}<td class="cd ad">${r.b}</td>`}</tr>`;
    return `<div class="dv"><div class="dvh"><span>${fs.length} ${fs.length === 1 ? "file" : "files"} · <span class="ok2">+${fs.reduce((s, f) => s + f.ad, 0)}</span> <span class="bad2">−${fs.reduce((s, f) => s + f.rm, 0)}</span></span><span class="sp"></span><div class="tabs"><button type="button" data-dm="u" class="${dm === "u" ? "on" : ""}">unified</button><button type="button" data-dm="s" class="${dm === "s" ? "on" : ""}">split</button></div></div>
      ${fs.map((f) => `<details open><summary><span class="fn">${esc(f.nm)}</span><span class="ok2">+${f.ad}</span> <span class="bad2">−${f.rm}</span></summary><div class="tw"><table class="dt${dm === "s" ? " sp2" : ""}">${f.r.map(dm === "s" ? Sp : U).join("")}</table></div></details>`).join("")}</div>`;
  };
  B.addEventListener("click", (e) => {
    const b = e.target.closest("[data-dm]");
    if (!b) return;
    dm = b.dataset.dm;
    try { localStorage.setItem("ao.dm", dm); } catch {}
    const v = B.querySelector(".dv");
    if (v) v.outerHTML = dview(ldf);
  });

  const repos = async () => {
    const config = await get("/api/cfg");
    const diagnostics = await get("/api/failures").catch(() => null);
    show("Repos", "repos");
    const rs = config.repos;
    const privateRepo = config.private_installation === true;
    const generations = new Map(rs.map((repo) => [repo.full, repo.merge_activation]));
    const validGeneration = (value) => typeof value === "string" && /^[0-9a-f]{32}$/.test(value);
    const detectLabel = privateRepo ? "Autorizar leitura e detetar testes" : "Detect test command";
    let op = new Set();
    try { op = new Set(JSON.parse(sessionStorage.getItem("ao.ro") || "[]")); } catch {}
    const chip = (c, t, ti) => `<span class="chip ${c}" title="${esc(ti || "")}">${t}</span>`;
    const st = (r) => {
      const x = r.st || {}, c = [];
      if (!yes(r.on_)) c.push(chip("", "paused", "Not active"));
      if (!r.ci) c.push(chip("bad", "no tests", "No test command"));
      if (x.red) c.push(chip("bad", "main red", "CI is red on the default branch, jobs wait"));
      if (x.hunt_health?.blocked) c.push(chip("bad", "HUNT suspenso", "Falhas repetidas de preparação; consulte o diagnóstico"));
      if (yes(r.iss)) c.push(chip(x.iv > 0 ? "" : "info", x.iv > 0 ? `issues · every ${x.iv >= 60 ? x.iv / 60 + " h" : x.iv + " min"}` : "issues", x.iv > 0 ? "Issues here rarely become PRs, so the Scout checks less often" : "Works on open issues"));
      if (yes(r.hunt)) c.push(chip("info", "hunt", "Hunts for bugs itself"));
      if (yes(r.feat)) c.push(chip("info", "features", "Builds requested features"));
      c.push(chip(r.mode === "auto" ? "ok" : "", r.mode === "auto" ? "auto PR" : "approve", r.mode === "auto" ? "Submits pull requests automatically" : "Waits for your approval"));
      return c.join("");
    };
    const nums = (r) => {
      const x = r.st || {};
      const it = (v, l, c, ti) => `<span title="${esc(ti)}"><b class="${c || ""}">${v ?? 0}</b> ${l}</span>`;
      return [it(x.m14, "merged", "ok2", "Merged in the last 14 days"), it(x.op, "open", "", "Open pull requests"), x.old ? it(x.old, "open > 7 d", "bad2", "Open longer than 7 days without merge") : "", yes(r.iss) ? it(`${x.ik || 0}/${x.is || 0}`, "issues → PR", x.is >= 30 && !x.ik ? "bad2" : "", "Issues taken in the last 14 days that became a pull request") : "", it(x.q, "queued", "", "Jobs waiting in Vet or ready"), it(usd(x.usd || 0), "14 d", "", "API cost in the last 14 days")].filter(Boolean).join("");
    };
    B.innerHTML = `<div class="sec"><div class="box"><form id="fa" class="acts" style="margin:0"><input type="text" name="full" placeholder="Add a repository: owner/name or GitHub link" style="flex:1;min-width:200px"><button class="pri">Add</button></form><div class="msg" id="am"></div></div></div>
    <div class="sec"><div class="rh"><h4>${rs.length} ${rs.length === 1 ? "repository" : "repositories"}</h4>${rs.length > 4 ? `<input type="text" id="rq" placeholder="Filter" autocomplete="off">` : ""}</div>${rs.map((r) => `<form class="box rr" data-r="${esc(r.full)}"><details ${op.has(r.full) ? "open" : ""}><summary><span class="rn">${esc(r.full)}</span><span class="rc">${st(r)}</span><span class="rs">${nums(r)}</span></summary>
      ${r.ci ? "" : `<div class="warn">No test command found. Enter the command that runs this repository's tests, otherwise nothing happens here.</div>`}
      <div class="fm">
        <label>Status</label>${tg("on_", r.on_, "active")}
        <label>Work on</label><div class="acts" style="margin:0">${tg("iss", r.iss, "open issues")}${tg("hunt", r.hunt, "hunt for bugs itself")}${tg("feat", r.feat, "build requested features")}</div>
        <label>Skip labels</label><input type="text" name="skl" value="${esc(r.skl || "")}" placeholder="e.g. area:kernel, needs-design">
        <div class="hint">Issues with one of these labels are never picked up. Labels like paused, blocked, on hold, epic or tracking are always skipped.</div>
        <label>Test command</label><input type="text" name="ci" value="${esc(r.ci)}" placeholder="e.g. cargo test, npm test, pytest">
        <div class="hint">Runs from the repository root. A fix is only submitted when this passes.</div>
        ${privateRepo ? '<div class="hint">A deteção lê os ficheiros de configuração da revisão verificada uma vez. Pode rever a sugestão sem ativar o repositório.</div>' : ""}
        <label>Automatic merge</label>${tg("merge", r.merge ?? 1, "merge bug-fix PRs when GitHub checks pass")}
        <div class="hint">Only new Apollo Office bug-fix PRs qualify. Features and existing PRs stay untouched. Missing, pending or failed checks leave the PR open; GitHub branch rules and merge queues still apply.</div>
        <label>Setup command</label><input type="text" name="setup" value="${esc(r.setup)}" placeholder="optional, e.g. npm ci">
        <div class="hint">Runs before every job, after checkout.</div>
        <label>PR language</label><select name="lang" aria-label="Idioma das Pull Requests"><option value="en" ${r.lang !== "pt-PT" ? "selected" : ""}>English</option><option value="pt-PT" ${r.lang === "pt-PT" ? "selected" : ""}>Português de Portugal (PT-PT)</option></select>
        <label>Code trust</label><select name="trust"><option value="trusted" ${r.trust !== "untrusted" ? "selected" : ""}>trusted · shared worker</option><option value="untrusted" ${r.trust === "untrusted" ? "selected" : ""}>untrusted · own isolated container</option></select><div class="hint">Untrusted repositories run only on Docker machines that accept them, in a container with only their own checkout and build cache.</div>
        <label>Pull requests</label><select name="mode"><option value="ask" ${r.mode !== "auto" ? "selected" : ""}>wait for my approval</option><option value="auto" ${r.mode === "auto" ? "selected" : ""}>submit automatically</option></select>
        <label>Encaminhar revisões para correção</label>${tg("steward_repair", r.steward_repair, "Criar trabalhos de revisão apenas para PRs próprias com pedidos humanos validados")}
        <div class="hint">Desligado por defeito. Requer pedido CHANGES_REQUESTED no HEAD atual, autor com permissões, Guard aprovado, ausência de duplicações e de trabalho de revisão pendente. Encaminha para o Fixer e os gates habituais; não faz merge.</div>
        <label>Fechar PRs substituídas</label>${tg("steward_close", r.steward_close, "Fechar automaticamente PRs próprias já substituídas")}
        <div class="hint">Desligado por defeito. Só fecha uma PR sua quando outra PR sua, para a branch principal, já foi integrada e fechou a mesma issue. Confirma o estado atual no GitHub e deixa um comentário com a PR que a substituiu.</div>
        <label>Integração automática (restrita)</label>${tg("auto_merge", r.auto_merge, "Integrar PRs elegíveis após verificar os requisitos")}
        <div class="hint">Quando a branch é protegida, exige checks GitHub obrigatórios e aprovação humana independente.</div>
        <label>Modo local sem plano GitHub pago</label>${tg("local_merge", r.local_merge, "Permitir integrações com provas de CI e revisão independente guardadas no ApolloOffice")}
        <div class="warn">Exige também Integração automática ativada. Só considera PRs criadas e acompanhadas pelo ApolloOffice, no HEAD e base verificados, com testes bem-sucedidos e parecer independente no mesmo conteúdo, sem comentários pendentes, conflitos, sobreposições ou ficheiros sensíveis. A proteção local NÃO impede pushes diretos nem substitui a proteção GitHub. Desligado por defeito.</div>
        <label>Recuperação segura de drops</label>${tg("auto_recover_drops", r.auto_recover_drops, "Repetir apenas falhas temporárias anteriores à publicação")}
        <div class="hint">Desligado por defeito. No máximo duas tentativas nas 48 horas após o drop, com intervalo mínimo de cinco minutos. Nunca retenta drops deliberados, revisões rejeitadas, trabalhos publicados ou com aprovação anterior. Cada tentativa volta aos gates normais.</div>
        <label>Limits</label><div class="lm"><span>open</span><input type="number" name="maxo" min="0" max="10000" value="${r.maxo}"><span>new per day</span><input type="number" name="maxd" min="0" max="10000" value="${r.maxd}"><span>USD per day</span><input type="number" name="bud" min="0" step="0.01" value="${r.bud || 0}"></div>
        <div class="hint">Most open PRs at once and new PRs per day; set either to 0 for no limit. The daily budget counts API keys only; 0 = no limit.</div>
        <label>PR footer</label>${tg("nm", r.nm ?? 1, "mention ApolloOffice with a link")}
        <div class="hint">The AI note and the Co-Authored-By trailers are always added.</div>
        <label>Your rules</label><textarea name="rules" placeholder="optional, e.g. never touch the plugin API">${esc(r.rules)}</textarea>
      </div>
      <div class="acts"><button class="pri" data-op="set" disabled>Saved</button><button type="button" data-op="detect">${detectLabel}</button><span class="sp"></span><button type="button" class="dng" data-op="del">Remove</button></div><div class="msg" role="status"></div></details></form>`).join("") || `<div class="empty">No repository yet.</div>`}</div>`;
    if (!diagnostics || diagnostics.jobs?.length || diagnostics.blocked?.length) {
      const section = document.createElement("section");
      section.className = "sec";
      const blocked = (diagnostics?.blocked || []).map(({ repo, health }) => {
        const when = new Date(health.until).toLocaleString("pt-PT");
        return `<div class="box"><b>${esc(repo)}</b><div class="warn">Hunter suspenso após ${Number(health.failures) || 0} falhas de ${esc(health.stage || "preparação")} · até ${esc(when)}</div><div class="acts"><button type="button" data-reset-hunt="${esc(repo)}">Repor após corrigir o ambiente</button></div></div>`;
      }).join("");
      const drops = (diagnostics?.jobs || []).map((j) =>
        `<div class="ck"><span class="pill bad">DROP #${Number(j.id)}</span><div><a href="#" data-j="${Number(j.id)}">${esc(j.repo)} · ${esc(j.stage || "erro")}</a><div class="hint">${esc(j.why || "")}</div></div></div>`
      ).join("");
      section.innerHTML = `<h4>Diagnóstico de execução</h4><div class="hint">Falhas recentes e suspensões do Hunter. Os detalhes de cada trabalho incluem a fase, o código de saída e a mensagem sanitizada.</div>${blocked}<div class="box">${drops || '<div class="empty">Sem falhas recentes.</div>'}</div>`;
      if (!diagnostics) {
        section.innerHTML = '<h4>Diagnóstico de execução</h4><div class="box"><div class="warn">Não foi possível carregar os diagnósticos. O estado das suspensões é desconhecido.</div><div class="acts"><button type="button" data-retry-failures>Tentar novamente</button></div></div>';
      }
      B.prepend(section);
      section.querySelector("[data-retry-failures]")?.addEventListener("click", () => {
        repos().catch(() => {});
      });
      for (const button of section.querySelectorAll("[data-reset-hunt]")) {
        button.onclick = async () => {
          button.disabled = true;
          const previousLabel = button.textContent;
          try {
            const result = await post({ a: "reset-hunt", repo: button.dataset.resetHunt });
            if (result.error) throw new Error(result.error);
            await repos();
          } catch (error) {
            button.textContent = error?.message || "Erro de ligação; tentar novamente";
            button.title = previousLabel;
            button.disabled = false;
          }
        };
      }
    }
    if ($("rq")) $("rq").oninput = (e) => { const q = e.target.value.trim().toLowerCase(); for (const f of B.querySelectorAll("form.rr")) f.hidden = q && !f.dataset.r.toLowerCase().includes(q); };
    for (const d of B.querySelectorAll("form.rr details")) d.ontoggle = () => {
      const k = d.closest("form").dataset.r;
      d.open ? op.add(k) : op.delete(k);
      try { sessionStorage.setItem("ao.ro", JSON.stringify([...op])); } catch {}
    };
    $("fa").onsubmit = async (e) => {
      e.preventDefault();
      const b = e.target.querySelector("button"), m = $("am");
      busy(b, true, "Adding…");
      const r = await post({ op: "add", full: e.target.full.value }, "/api/repo");
      busy(b, false, "Add");
      if (r.error) { m.className = "msg bad2"; m.textContent = r.error; return; }
      await repos();
      const n = $("am");
      n.className = "msg";
      n.textContent = privateRepo
        ? `${r.full} ficou em pausa. Introduza o comando de testes ou autorize uma leitura para o detetar. Ative o repositório apenas depois de rever as definições.`
        : `Added ${r.full} paused. ` + (r.ci ? `Review the test command ${r.ci}${r.setup ? " (setup: " + r.setup + ")" : ""}.` : "Enter a test command.") + " Select active and save to enable this repository.";
    };
    for (const f of B.querySelectorAll("form[data-r]")) {
      const save = f.querySelector('[data-op="set"]');
      const remove = f.querySelector('[data-op="del"]');
      const message = f.querySelector(".msg");
      let generation = generations.get(f.dataset.r);
      let edits = 0, pending = false;
      const resetRemove = () => {
        delete remove.dataset.sure;
        remove.textContent = "Remove";
      };
      const edited = () => {
        edits += 1;
        resetRemove();
        if (!pending) busy(save, false, "Save changes");
        message.textContent = "";
      };
      f.addEventListener("input", edited);
      f.addEventListener("change", edited);
      f.onsubmit = (e) => e.preventDefault();
      f.onclick = async (e) => {
        const b = e.target.closest("button[data-op]");
        if (!b) return;
        e.preventDefault();
        if (pending) return;
        const op = b.dataset.op, full = f.dataset.r;
        if (op === "del" && remove.dataset.sure !== "1") {
          remove.dataset.sure = "1";
          remove.textContent = "Click again to remove";
          return;
        }
        resetRemove();
        if (privateRepo && op === "set") {
          // An empty input converts to numeric zero, which removes a limit.
          const blank = [...f.querySelectorAll('input[type="number"]')].find((input) => !input.value);
          if (blank) {
            message.textContent = "Indique um limite. Use zero apenas para autorizar a utilização sem limite.";
            blank.focus();
            return;
          }
        }
        const request = { ...(op === "set" ? fv(f) : {}), op, full };
        if (privateRepo) {
          if (!validGeneration(generation)) {
            message.textContent = "Reabra a lista para confirmar o repositório.";
            return;
          }
          if (op === "detect") request.access = "read_once";
          request.generation = generation;
        }
        const version = edits;
        let saved = false;
        pending = true;
        message.className = "msg";
        message.textContent = "";
        busy(b, true, op === "detect" ? (privateRepo ? "A verificar…" : "Detecting…") : op === "set" ? "Saving…" : "Removing…");
        try {
          const r = await post(request, "/api/repo");
          if (!f.isConnected || cur !== "repos" || dr.hidden) return;
          if (r.error) {
            message.className = "msg bad2";
            message.textContent = r.error;
            return;
          }
          if (op === "del") return repos();
          if (privateRepo && (op === "set" || r.identity_only === true)) {
            if (!validGeneration(r.generation) || r.generation === generation
                || (r.identity_only !== true && r.saved !== true)) {
              generation = null;
              message.textContent = "Reabra a lista para confirmar o repositório.";
              return;
            }
            generation = r.generation;
            if (r.identity_only === true) {
              message.textContent = op === "detect"
                ? "Identidade registada. Autorize outra vez para ler a configuração."
                : "Identidade registada. Reveja as definições e confirme de novo para ativar.";
              return;
            }
          }
          if (edits !== version) {
            message.textContent = op === "set"
              ? "A versão anterior foi guardada. As novas alterações continuam por guardar."
              : "O formulário mudou. Mantivemos as suas alterações.";
            return;
          }
          if (op === "set") {
            saved = true;
            return;
          }
          if (privateRepo && (typeof r.source_sha !== "string" || !/^[0-9a-f]{40}$/.test(r.source_sha))) {
            message.textContent = "Não foi possível confirmar a revisão.";
            return;
          }
          if (r.ci) {
            f.ci.value = r.ci;
            if (r.setup && !f.setup.value) f.setup.value = r.setup;
            f.dispatchEvent(new Event("change"));
            message.textContent = privateRepo
              ? `Sugestão da revisão ${r.source_sha.slice(0, 12)}. Reveja os comandos antes de guardar.`
              : "Detected. Save to keep it.";
          } else {
            message.textContent = privateRepo ? "Não foi detetado um comando de testes." : "Nothing detected.";
          }
        } catch {
          message.className = "msg bad2";
          message.textContent = "Não foi possível confirmar a operação. Reabra a lista antes de tentar novamente.";
        } finally {
          pending = false;
          if (op === "detect") busy(b, false, detectLabel);
          if (op === "del") busy(b, false, "Remove");
          if (op === "set" || version !== edits) busy(save, saved, saved ? "Saved" : "Save changes");
        }
      };
    }
  };

  const hosts = async () => {
    cfg = await get("/api/cfg");
    show("Machines", "hosts");
    const hs = cfg.hosts;
    const hl = hs.some((h) => h.id === "local");
    const form = (h, nw) => `<form class="box" data-h="${esc(h.id || "")}" data-new="${nw ? 1 : ""}"><div class="hd2"><b>${nw ? (h.id === "local" ? "This computer" : "SSH machine") : esc(h.id) + (h.ssh ? " · ssh " + esc(h.ssh) : " · this computer")}</b>${nw ? "" : tg("on", h.on_, "active")}</div>
      <div class="fm">
        ${nw && h.id !== "local" ? `<label>SSH host</label><input type="text" name="ssh" placeholder="alias from ~/.ssh/config or user@host"><div class="hint">Key login must work without a password prompt.</div>` : ""}
        <label>Accepts</label><select name="trust"><option value="any" ${(h.trust || "any") === "any" ? "selected" : ""}>trusted and untrusted repositories</option><option value="trusted" ${h.trust === "trusted" ? "selected" : ""}>trusted repositories only</option><option value="untrusted" ${h.trust === "untrusted" ? "selected" : ""}>untrusted repositories only</option></select>
        <label>Isolation</label><select name="dk"><option value="1" ${h.dk !== 0 ? "selected" : ""}>Docker container (recommended)</option><option value="0" ${h.dk === 0 ? "selected" : ""}>directly on the machine</option></select>
        <div class="hint raw" ${h.dk === 0 ? "" : "hidden"}><span style="color:var(--bad)">Workers build and run code from the repositories you add, directly with your user account, which can reach your GitHub, Claude and SSH logins on this machine. Only do this for repositories you trust.</span><br>${tg("raw", h.dk === 0 && !nw, "I understand")}</div>
        <label>Parallel jobs</label><input type="number" name="ln" min="1" max="8" value="${h.ln || 1}">
        <label>Parallel test runs</label><input type="number" name="ci" min="1" max="8" value="${h.ci || 1}">
        <label>CPU limit</label><input type="number" name="cpu" min="0" value="${h.cpu || 0}"><div class="hint">Cores for the Docker container. 0 = all but one.</div>
        <label>Skip repos</label><input type="text" name="no" value="${esc(h.no || "")}" placeholder="optional, e.g. owner/big-repo, other-repo"><div class="hint">Repositories this machine never builds, for example because they are too large for it.</div>
        <label>Disk limit (GB)</label><input type="number" name="gb" min="5" value="${h.gb || 50}">
        <div class="hint">Old clones and build folders are deleted above this, or when less than 20 GB are free.</div>
      </div>
      <div class="acts"><button class="pri" data-op="set">${nw ? "Add" : "Save"}</button>${nw ? "" : `<span class="sp"></span><button type="button" class="dng" data-op="del">Remove</button>`}</div><div class="msg ${h.setup_pending || h.setup_uncertain ? "bad2" : ""}" role="status">${h.setup_uncertain ? "Storage confirmation failed. Restart Apollo Office before retrying or removing this machine." : h.setup_pending ? "Setup was interrupted. Click Save to retry, or Remove to cancel it." : ""}</div></form>`;
    B.innerHTML = `<div class="sec"><h4>Machines that build and test</h4>${hs.map((h) => form(h, false)).join("") || `<div class="empty">No machine yet. Add this computer below.</div>`}</div>
    <div class="sec"><h4>Add</h4>${hl ? "" : form({ id: "local", dk: 1 }, true)}${form({ id: "", dk: 1 }, true)}</div>`;
    for (const f of B.querySelectorAll("form[data-h]")) {
      f.dk.onchange = () => { f.querySelector(".raw").hidden = f.dk.value === "1"; };
      f.onsubmit = (e) => e.preventDefault();
      f.onclick = async (e) => {
        const b = e.target.closest("button[data-op]");
        if (!b) return;
        e.preventDefault();
        const m = f.querySelector(".msg"), v = fv(f);
        let id = f.dataset.h;
        if (!id) id = (v.ssh || "").replace(/^.*@/, "").replace(/[^A-Za-z0-9._-]/g, "-").slice(0, 40);
        if (b.dataset.op === "del") {
          if (b.dataset.sure !== "1") { b.dataset.sure = "1"; b.textContent = "Click again to remove"; return; }
          await post({ op: "del", id }, "/api/host");
          return hosts();
        }
        const ex = hs.find((x) => x.id === id);
        const body = { op: "set", id, ssh: v.ssh ?? ex?.ssh ?? "", dk: v.dk === "1", raw: !!v.raw, ln: v.ln, ci: v.ci, gb: v.gb, cpu: v.cpu, no: v.no, trust: v.trust ?? ex?.trust ?? "any", on: v.on ?? true };
        busy(b, true, body.dk ? "Setting up Docker (first time takes several minutes)…" : "Checking…");
        m.className = "msg"; m.textContent = "";
        const r = await post(body, "/api/host");
        busy(b, false, f.dataset.new ? "Add" : "Save");
        if (r.error) { m.className = "msg bad2"; m.textContent = r.error; return; }
        if (!r.ok) { m.className = "msg bad2"; m.textContent = "Saved, but the machine is not ready: " + (r.m || ""); return; }
        hosts();
      };
    }
  };

  const RK = { scout: [["scout", "Model"]], guard: [["guard", "Model"]], vet: [["vet", "Model"]], watcher: [["watcher", "Model"]], hunter: [["hunter", "Model"]], reviewer: [["reviewer", "Model"]], repro: [["repro", "First try"], ["repro2", "Second try"]], fixer: [["fixer", "Model"], ["big", "Complex bugs + fallback"]] };
  const TOOLS = ["hunter", "repro", "fixer"];
  const split = (v) => { const i = (v || "").indexOf(":"), p = i > 0 ? v.slice(0, i) : ""; return cfg.prov.some((x) => x.id === p) ? [p, v.slice(i + 1)] : ["cc", v || ""]; };
  const join = (p, m) => (p === "cc" ? m : p + ":" + m);

  const role = async (w) => {
    cfg = await get("/api/cfg");
    show((window.AO.NM?.[w] || w) + " · model", "role");
    const s = cfg.set, ks = RK[w];
    const popt = (sel) => cfg.prov.map((p) => `<option value="${p.id}" ${p.id === sel ? "selected" : ""}>${esc(p.nm)}${p.has ? "" : " (no key yet)"}</option>`).join("");
    B.innerHTML = `<form id="fr">${ks.map(([k, l]) => { const [p, m] = split(s.md[k]); return `<div class="sec"><h4>${esc(l)}</h4><div class="box" data-k="${k}"><div class="fm" style="margin:0">
        <label>Provider</label><select data-p>${popt(p)}</select>
        <label>Model</label><input type="text" data-m list="dl-${k}" value="${esc(m)}" placeholder="model id"><datalist id="dl-${k}"></datalist>
        <div class="hint" data-h></div>
      </div><div class="acts"><button type="button" data-t>Test</button></div><div class="msg" data-r></div></div></div>`; }).join("")}
      ${w === "fixer" ? `<div class="sec"><div class="box">${tg("big", s.big, "Use this model for complex jobs. If Fixer uses Ollama, it falls back here after a model or output error, give-up, or failed verification, CI, or review. This fallback requires a Codex destination; free-first routing follows its separate plan.")}</div></div>` : ""}
      ${TOOLS.includes(w) ? `<div class="msg">This worker reads and edits code with tools. Small local models often fail here; a strong model saves time and tokens.</div>` : ""}
      <div class="acts"><button class="pri">Save</button></div><div class="msg" id="rm"></div></form>`;
    for (const bx of B.querySelectorAll(".box[data-k]")) {
      const ps = bx.querySelector("[data-p]"), mi = bx.querySelector("[data-m]"), dl = bx.querySelector("datalist"), h = bx.querySelector("[data-h]");
      const fill = async (reset) => {
        const pv = cfg.prov.find((x) => x.id === ps.value);
        h.textContent = !pv.has ? "Add the API key for this provider in Settings first." : pv.id === "ollama" ? "Runs on " + pv.base : pv.cli ? "Uses the CLI login on this computer." : "";
        dl.innerHTML = pv.ms.map((m) => `<option value="${esc(m)}">`).join("");
        if (reset) mi.value = pv.ms[0] || "";
        if (!pv.has) return;
        const r = await get("/api/models?p=" + pv.id);
        if (r.ms?.length) { dl.innerHTML = r.ms.map((m) => `<option value="${esc(m)}">`).join(""); if (reset && !mi.value) mi.value = r.ms[0]; }
        else if (r.error) h.textContent = "Could not list models: " + r.error;
      };
      ps.onchange = () => fill(true);
      fill(false);
      bx.querySelector("[data-t]").onclick = async (e) => {
        const b = e.target, m = bx.querySelector("[data-r]");
        busy(b, true, "Testing…"); m.className = "msg"; m.textContent = "";
        const r = await post({ md: join(ps.value, mi.value.trim()) }, "/api/test");
        busy(b, false, "Test");
        m.className = r.ok ? "msg" : "msg bad2"; m.textContent = r.ok ? "Answer: " + r.m : r.m;
      };
    }
    $("fr").onsubmit = async (e) => {
      e.preventDefault();
      const md = {};
      for (const bx of B.querySelectorAll(".box[data-k]")) md[bx.dataset.k] = join(bx.querySelector("[data-p]").value, bx.querySelector("[data-m]").value.trim());
      const body = { md };
      const bg = $("fr").querySelector("[name=big]");
      if (bg) body.big = bg.checked;
      const r = await post(body, "/api/set");
      $("rm").className = r.error ? "msg bad2" : "msg";
      $("rm").textContent = r.error || "Saved.";
    };
  };
  A.role = role;

  const bindTransfers = () => {
    const limit = 1024 * 1024;
    const save = $("ex"), open = $("im"), file = $("imf"), status = $("xm");
    const active = () => cur === "set" && $("xm") === status;
    const tell = (target, message, failed = false) => {
      target.className = failed ? "msg bad2" : "msg";
      target.textContent = message;
    };
    const pending = (on) => { save.disabled = open.disabled = file.disabled = on; };
    const request = async (path, body) => {
      const options = { mode: "same-origin", redirect: "error", cache: "no-store" };
      if (body) {
        options.method = "POST";
        options.headers = { "content-type": "application/json", "x-ao": "1" };
        options.body = body;
      }
      const response = await fetch(path, options);
      const type = response.headers.get("content-type")?.split(";")[0].trim().toLowerCase();
      if (type !== "application/json") throw new Error("format");
      return response;
    };
    save.onclick = async () => {
      if (save.disabled) return;
      pending(true);
      try {
        const response = await request("/api/export");
        if (!response.ok) throw new Error("export");
        const blob = await response.blob();
        if (!blob.size || blob.size > limit) throw new Error("size");
        const data = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(await blob.arrayBuffer()));
        if (typeof data?.apollo_office !== "string" || !Array.isArray(data.repos)
            || !Array.isArray(data.hosts) || !data.set || typeof data.set !== "object"
            || Array.isArray(data.set) || data.error) throw new Error("incomplete");
        if (!active()) return;
        // Download the server bytes, preserving numeric identifiers and the upload limit.
        const url = URL.createObjectURL(blob);
        const link = document.createElement("a");
        link.href = url;
        link.download = "apollo-office-" + new Date().toISOString().slice(0, 10) + ".json";
        document.body.appendChild(link);
        try { link.click(); } finally {
          link.remove();
          setTimeout(() => URL.revokeObjectURL(url), 1000);
        }
        tell(status, "Transferência iniciada.");
      } catch {
        tell(status, "Não foi possível obter uma cópia completa. Verifique a configuração e a sessão.", true);
      } finally { pending(false); }
    };
    open.onclick = () => file.click();
    file.onchange = async () => {
      const source = file.files[0];
      file.value = "";
      if (!source || file.disabled) return;
      if (!source.size || source.size > limit) {
        tell(status, "Selecione um ficheiro JSON não vazio até 1 MiB.", true);
        return;
      }
      if (!confirm("Importar as definições deste ficheiro, incluindo limites de despesa e modelos? Os repositórios e máquinas existentes mantêm as definições locais. As novas entradas ficam inativas.")) return;
      pending(true);
      let confirmed = false;
      try {
        // Send the original bytes. Parsing and re-encoding here would discard duplicate keys.
        const response = await request("/api/import", source);
        const result = await response.json();
        if (!active()) return;
        if (response.status === 400 && result?.error) {
          tell(status, "Importação recusada. Verifique o ficheiro e as permissões desta instalação.", true);
          return;
        }
        if (!response.ok || result?.ok !== true || typeof result.m !== "string") throw new Error("import");
        confirmed = true;
        await settings();
        if (cur === "set" && $("xm")) tell($("xm"), result.m);
      } catch {
        if (active()) tell(status, confirmed
          ? "Definições importadas. Reabra o painel para as consultar."
          : "Não foi possível confirmar a importação. Verifique as definições antes de repetir.", true);
      } finally { pending(false); }
    };
  };

  let mainCheck = null;
  const settings = async () => {
    cfg = await get("/api/cfg");
    show("Settings", "set");
    const s = cfg.set, u = cfg.upd || {};
    const remote = cfg.private_installation && window.location?.protocol === "https:";
    const inbound = !cfg.private_installation && cfg.api.inbound_reports === true;
    const keys = cfg.prov.filter((p) => p.key);
    const ol = cfg.prov.find((p) => p.id === "ollama");
    const vg = (x, y) => { const a = String(x || "").replace(/^v/, "").split(".").map(Number), b = String(y || "").replace(/^v/, "").split(".").map(Number); for (let i = 0; i < 3; i++) if ((a[i] || 0) !== (b[i] || 0)) return (a[i] || 0) > (b[i] || 0); return false; };
    const nu = u.configured === true && u.ready && vg(u.ready, A.S?.v);
    const ust = !u.configured ? "Canal de versões assinadas não configurado." : nu ? `Versão assinada ${esc(u.ready)} descarregada e pronta a instalar após pausa e validações.` : u.err ? `Erro na verificação do canal assinado: ${esc(u.err)}` : u.latest ? `Última versão assinada: ${esc(u.latest)}. Este indicador não reflete o último commit da main.` : "Canal assinado ainda não verificado.";
    const mainMessage = () => {
      if (!mainCheck) return "A branch main é verificada separadamente da versão assinada instalada.";
      if (!mainCheck.ok) return `Não foi possível comparar a main: ${mainCheck.m || mainCheck.error || "erro desconhecido"}`;
      const r = mainCheck.r || {}, sha = String(r.sha || "").slice(0, 12);
      const ahead = Number(r.ahead) || 0, behind = Number(r.behind) || 0;
      if (r.status === "ahead") return `Código mais recente no GitHub: main ${sha} — ${ahead} commit(s) depois da release ${r.tag}. Este código ainda não é uma atualização assinada instalável pelo botão.`;
      if (r.status === "diverged") return `Histórias divergentes: main ${sha} tem ${ahead} commit(s) que não estão na release ${r.tag}; a release tem ${behind} commit(s) que não estão na main. Compare antes de instalar.`;
      if (r.status === "identical") return `A main coincide com a release GitHub ${r.tag} (SHA ${sha}). Isto não comprova qual o commit do executável local.`;
      return `A main está atrás da release GitHub ${r.tag} em ${behind} commit(s) (SHA ${sha}). Compare antes de instalar.`;
    };
    const refreshMainMessage = () => {
      const message = $("umain");
      if (!message) return;
      message.className = mainCheck?.ok ? "msg" : "msg bad2";
      message.textContent = mainMessage();
    };
    const TB = [["gen", "General"], ["md", "Models"], ["prov", "Providers"], ["ntf", "Notifications"], ["int", "Integrations"], ["sys", "System"]];
    let tb = "gen";
    try { tb = localStorage.getItem("ao.st") || "gen"; } catch {}
    if (!TB.some(([k]) => k === tb)) tb = "gen";
    B.innerHTML = `<div class="tabs stb" role="tablist">${TB.map(([k, l]) => `<button type="button" role="tab" data-tb="${k}">${l}</button>`).join("")}</div><form id="fs">
      <div data-tab="prov" class="sec"><h4>Providers</h4><div class="box"><div class="fm" style="margin:0">
        ${keys.map((p) => `<label>${esc(p.nm)}</label><input type="password" autocomplete="off" data-key="${p.id}" placeholder="${p.has ? "saved · type to replace, clear with a single space" : "API key"}">`).join("")}
        <label>Claude Code token</label><input type="password" autocomplete="off" data-key="cc" placeholder="${cfg.prov.find((p) => p.id === "cc").tok ? "saved · type to replace, clear with a single space" : "optional, from claude setup-token"}">
        ${cfg.private_installation ? '<div class="hint">Use the service account login. The private installation only accepts models enabled by the operator.</div>' : `<label>or keychain item</label><input type="text" name="cckc" value="${esc(s.prov?.cc?.kc || "")}" placeholder="optional, macOS keychain service name">
        <div class="hint">Without a token Claude Code uses its own login on this computer.</div>
        <label>Ollama address</label><input type="text" name="ollama" value="${esc(s.prov?.ollama?.base || "")}" placeholder="${esc(ol.dbase)}">
        <label>Ollama context</label><input type="number" name="octx" min="2048" step="1024" value="${s.prov?.ollama?.ctx || 32768}"><div class="hint">Tokens per request. Ollama's default of 4096 is too small for the workers.</div>`}
        <div class="hint">Keys are stored encrypted on this computer. Claude Code and Codex use their own CLI logins. Pick a model per worker under Models below.</div>
      </div></div></div>
      <div data-tab="md" class="sec"><h4>Models</h4><div class="box"><div class="fm" style="margin:0">
        ${["scout", "guard", "vet", "hunter", "repro", "fixer", "reviewer", "watcher"].map((w) => `<label>${esc(A.NM?.[w] || w)}</label><div class="ck"><span style="flex:1">${RK[w].map(([k, l]) => esc((RK[w].length > 1 ? l + ": " : "") + (A.mdn ? A.mdn(s.md[k]) : s.md[k]))).join(" · ")}</span><button type="button" data-role="${w}">Change</button></div>`).join("")}
        <div class="hint">Also reachable with the gear on each worker's card.</div>
      </div></div></div>
      <div data-tab="gen" class="sec"><h4>Sign in</h4><div class="box">${remote ? '<div class="ck">Use a one-time VPN code for this browser. Manage sign-in and local API tokens on the service computer.</div>' : cfg.google ? `<div class="ck"><b class="ok2">Google</b> ${esc(cfg.google)} can sign in.</div><div class="acts"><button type="button" class="dng" id="gu">Disconnect Google</button></div>` : `<div class="ck">Sign in with a one-time link from <code>apollo-office login-link</code>, or connect a Google account.</div><div class="acts"><button type="button" id="gl">Connect Google account</button></div>`}</div></div>
      <div data-tab="gen" class="sec"><h4>Work</h4><div class="box"><div class="fm" style="margin:0">
        <label>Aprendizagem supervisionada</label>${tg("supervised_lessons", s.supervised_lessons, "Recolher e usar lições revistas pelo proprietário")}<div class="acts"><button type="button" id="reviewLessons">Rever lições</button></div><div class="hint">Só regras escritas e aprovadas por si, com evidência, âmbito de repositório e validade, entram no contexto. Nunca são promovidas automaticamente.</div>
        <label>Encaminhamento adaptativo</label>${tg("adaptive_routing", s.adaptive_routing, "Selecionar Fixer por disponibilidade e histórico")}<div class="hint">Opcional: apenas modelos de subscrição explicitamente definidos em Fixer e Big, distintos do Reviewer. Sem modelos locais nem novas rotas pagas. Mantém o modo staged e free-first.</div>
        ${tg("adaptive_support_routing", s.adaptive_support_routing, "Alternativa de subscrição para agentes de apoio")}<div class="hint">Scout, Guard, Vet, Watcher e Hunter podem escolher outro fornecedor de subscrição já definido nos agentes de apoio, Fixer ou Big ativo, apenas antes da chamada. Não altera o Reviewer, nem ativa APIs pagas ou modelos locais. O Hunter respeita a reserva Codex.</div>
        <label>Perfil de recursos</label><select name="resource_profile">${[["manual","Manual"],["economic","Económico"],["balanced","Equilibrado"],["performance","Desempenho"],["night","Noturno"]].map(([id,label])=>`<option value="${id}" ${(s.resource_profile || "manual")===id?"selected":""}>${label}</option>`).join("")}</select><div class="hint">Os perfis limitam apenas novas tarefas; nunca interrompem trabalho ativo. Manual mantém os limites existentes. Noturno limita a uma lane por máquina e desativa novas pesquisas.</div>
        <label>Reserva de quota Codex (%)</label><input type="number" name="codex_hunt_reserve_percent" min="0" max="100" step="1" value="${Number.isFinite(s.codex_hunt_reserve_percent)?s.codex_hunt_reserve_percent:15}"><div class="hint">Abaixo deste valor, novas pesquisas Codex aguardam. Não afeta tarefas em execução.</div>
        ${tg("codex_forecast_deferral", s.codex_forecast_deferral, "Adiar pesquisas Codex por previsão de esgotamento")}<div class="hint">Opcional. Uma previsão semanal recente de risco pode adiar novas pesquisas, sem bloquear reparações prioritárias nem revisões. Não é uma medição de quota restante.</div>
        <label>Hunters</label><input type="number" name="hunters" min="0" max="12" value="${s.hunters}"><div class="hint">How many bug hunts may run at once (only in repos with hunting on).</div>
        <label>Daily token limit</label><input type="number" name="tokday" min="0" value="${s.tokday}"><div class="hint">0 = no limit. The office always pauses when a provider reports a usage limit.</div>
        <label>Working hours</label><div class="acts" style="margin:0;align-items:center">${tg("whon", s.wh?.on, "only work from")}<input type="time" name="whf" value="${esc(s.wh?.from || "08:00")}" style="width:auto"> to <input type="time" name="wht" value="${esc(s.wh?.to || "22:00")}" style="width:auto"></div><div class="hint">Outside these hours the office pauses; running steps finish first. Times of this computer.</div>
      </div></div></div>
      <div data-tab="gen" class="sec"><h4>Appearance</h4><div class="box"><div class="fm" style="margin:0">
        <label>Theme</label><select id="thm"><option value="dark">Dark</option><option value="light">Light</option><option value="system">Like the system</option></select>
        <div class="hint">Saved in this browser.</div>
      </div></div></div>
      <div data-tab="ntf" class="sec"><h4>Notifications</h4><div class="box"><div class="fm" style="margin:0">
        <label>In this browser</label><label class="ck"><input type="checkbox" id="bnt"> show a desktop notification when a pull request waits for review</label>
        <div class="hint" id="bnh">Only while this tab is open somewhere.</div>
        ${cfg.private_installation ? '<div class="hint">External notification services are disabled for this private installation.</div>' : `<label>ntfy topic URL</label><input type="text" name="ntfy" value="${esc(s.ntfy)}" placeholder="https://ntfy.sh/your-secret-topic">
        <label>Discord webhook</label><input type="text" name="discord" value="${esc(s.discord)}" placeholder="https://discord.com/api/webhooks/…">`}
      </div><div class="acts"><button type="button" id="bt" ${cfg.private_installation ? "hidden disabled" : ""}>Send test</button></div></div></div>
      <div data-tab="int" class="sec"><h4>API</h4><div class="box">
        ${inbound ? "" : '<p class="msg">Incoming reports and webhooks are disabled. Tokens only allow read access.</p>'}
        <div class="ck">${cfg.api.on ? `<b class="ok2">On</b> token created ${new Date(cfg.api.t0).toLocaleDateString()}${cfg.api.last ? ", last used " + new Date(cfg.api.last).toLocaleString() : ", not used yet"}` : inbound ? "Off. Create a token to send bug reports from your own tools (error trackers, CI, scripts)." : "Off. A local token can read repositories and report status."}</div>
        ${remote ? '<p class="hint">API credentials are managed locally.</p>' : `<div id="atk" hidden><input type="text" readonly id="atv" style="margin-top:8px"><div class="hint" style="margin-top:6px">Copy it now, it is shown only once.</div></div>
        ${inbound ? `<pre class="df" style="margin-top:8px;white-space:pre-wrap">curl -X POST http://127.0.0.1:${cfg.api.port}/v1/report \\
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \\
  -d '{"repo":"owner/name","title":"Crash on empty input","body":"Steps and what happens","logs":"stack trace","src":"Sentry"}'</pre>
        <div class="hint">Or send <code>{"repo":"owner/name","issue":42}</code> to have an existing issue picked up now. <code>GET /v1/report?id=…</code> returns the state and the PR link. Reports go through Guard and Vet like issues; only this computer can reach the API.</div>` : `<div class="hint">Read-only endpoints on this computer include <code>GET /v1/repos</code> and <code>GET /v1/reports</code>.</div>`}
        <div class="acts"><button type="button" id="an">${cfg.api.on ? "Replace token" : "Create token"}</button>${cfg.api.on ? `<button type="button" class="dng" id="ao">Revoke</button>` : ""}</div>`}</div></div>
      ${inbound ? `<div data-tab="int" class="sec"><h4>Error trackers</h4><div class="box">
        <div class="ck">${cfg.hook.on ? `<b class="ok2">On</b> link created ${new Date(cfg.hook.t0).toLocaleDateString()}` : "Off. Create a link to let Sentry or GlitchTip send errors as reports."}</div>
        <div id="htk" hidden><input type="text" readonly id="htv" style="margin-top:8px"><div class="hint" style="margin-top:6px">Copy it now, the key is shown only once. Replace owner/name with the repository.</div></div>
        <div class="hint">Use only a trusted local sender. Prefer the <code>X-Hook-Key</code> header and remove the key from the URL when using that header. Never publish the local dashboard or its credentials.</div>
        <div class="acts"><button type="button" id="hn">${cfg.hook.on ? "Replace link" : "Create link"}</button>${cfg.hook.on ? `<button type="button" class="dng" id="ho">Revoke</button>` : ""}</div></div></div>` : cfg.hook.on && !remote ? '<div data-tab="int" class="sec"><h4>Error trackers</h4><div class="box"><p class="hint">The stored key is inactive. Revoke it to remove it.</p><button type="button" class="dng" id="ho">Revoke</button></div></div>' : ""}
      <div data-tab="sys" class="sec"><h4>Atualizações</h4><div class="box">${tg("updates", u.configured && s.updates, "instalar apenas releases assinadas deste fork quando o escritório estiver inativo")}<div class="msg" id="um">${ust}</div><div class="acts">${u.configured ? '<button type="button" id="uc">Verificar versão assinada</button>' : ""}${nu ? `<button type="button" class="pri" id="ua">Instalar versão assinada</button>` : ""}</div><div class="hint">Verificar não instala. A instalação pelo botão exige uma versão superior publicada e assinada com a chave de confiança do fork.</div><div class="msg" id="umain" aria-live="polite">${esc(mainMessage())}</div><div class="acts"><button type="button" id="umc">Comparar com a main do GitHub</button></div><div class="hint">A main pode conter correções ainda não publicadas como release assinada. ${cfg.private_installation ? "Instale apenas versões assinadas e verificadas com a chave de confiança do fork." : "Em instalações de desenvolvimento no CachyOS, o comando local <code>python3 ~/Downloads/atualizar-apollo-fixflow.py</code> usa a main. Confirme a origem do script e pause o escritório. Para produção, use o canal assinado."} A consulta da main não modifica o executável.</div></div></div>
      <div data-tab="sys" class="sec"><h4>Transferir configuração</h4><div class="box"><div class="ck">O ficheiro JSON contém definições, modelos e comandos dos repositórios. Proteja esta cópia. As credenciais do serviço e os endereços de notificação ficam de fora.</div>
        <div class="acts"><button type="button" id="ex">Exportar</button><button type="button" id="im">Importar…</button><input type="file" id="imf" accept="application/json,.json" hidden></div><div class="msg" id="xm" role="status"></div></div></div>
      <div data-tab="sys" class="sec"><h4>This installation</h4><div class="box"><div class="fm" style="margin:0">
        ${cfg.private_installation ? '<div class="hint">The service account manages private startup.</div>' : `<label>Start at login</label>${tg("auto", cfg.auto, "start ApolloOffice when I log in")}`}

        <label>Data folder</label><span class="mono" style="font-size:12px;word-break:break-all">${esc(cfg.data)}</span>
        <label>Version</label><span class="mono" style="font-size:12px">${esc(A.S?.v || "")} · ${esc(cfg.asset)}</span>
      </div></div></div>
      <div class="sbar" id="sbar" hidden><span id="sm">Unsaved changes</span><span class="sp"></span><button type="button" id="sx">Discard</button><button class="pri">Save</button></div></form>
      <div data-tab="sys" class="sec dz"><h4>Danger zone</h4><div class="box">
        <div class="dzr"><div><b>Sign out everywhere</b><div class="hint">Ends every session, including this one. You need a new link from <code>apollo-office login-link</code>.</div></div><button type="button" class="dng" data-dz="logout">Sign out everywhere</button></div>
        <div class="dzr"><div><b>Clear job history</b><div class="hint">Deletes finished and dropped jobs and their log. Pull requests and costs stay.</div></div><button type="button" class="dng" data-dz="history">Clear history</button></div>
        <div class="dzr"><div><b>Reset settings</b><div class="hint">Models, limits, budgets, notifications and paused workers go back to defaults. Keys, repositories and machines stay.</div></div><button type="button" class="dng" data-dz="reset">Reset settings</button></div>
        <div class="dzr"><div><b>Delete all data</b><div class="hint">Deletes repositories, machines, jobs, pull request history, costs, settings and stored API keys. Nothing on GitHub changes. Type <code>delete</code> to confirm.</div><input type="text" id="dzw" placeholder="delete" autocomplete="off" style="margin-top:6px;max-width:160px"></div><button type="button" class="dng" data-dz="wipe">Delete everything</button></div>
        <div class="msg" id="dzm"></div></div></div>`;
    // This fork must not advertise an enabled updater without a separate,
    // trusted release source and signing key.
    if (!u.configured) {
      const toggle = B.querySelector('input[name="updates"]');
      if (toggle) toggle.disabled = true;
    }
    const stab = (k) => {
      tb = k;
      try { localStorage.setItem("ao.st", k); } catch {}
      for (const b of B.querySelectorAll("[data-tb]")) b.classList.toggle("on", b.dataset.tb === k);
      for (const x of B.querySelectorAll("[data-tab]")) x.hidden = x.dataset.tab !== k;
    };
    for (const b of B.querySelectorAll("[data-tb]")) b.onclick = () => stab(b.dataset.tb);
    stab(tb);
    const ign = new Set(["thm", "bnt", "imf", "atv", "htv", "dzw"]);
    const dirty = (e) => { if (ign.has(e.target.id)) return; $("sbar").hidden = false; $("sbar").className = "sbar"; $("sm").className = ""; $("sm").textContent = "Unsaved changes"; };
    $("fs").addEventListener("input", dirty);
    $("fs").addEventListener("change", dirty);
    $("sx").onclick = () => settings();
    $("reviewLessons").onclick = () => lessons();
    $("thm").value = window.TH.get();
    $("thm").onchange = (e) => window.TH.set(e.target.value);
    try { $("bnt").checked = localStorage.getItem("ao.nt") === "1" && "Notification" in window && Notification.permission === "granted"; } catch {}
    if (!("Notification" in window)) { $("bnt").disabled = true; $("bnh").textContent = "This browser does not support notifications."; }
    $("bnt").onchange = async (e) => {
      let on = e.target.checked;
      if (on && Notification.permission !== "granted") on = (await Notification.requestPermission()) === "granted";
      e.target.checked = on;
      if (!on && e.target.checked !== on) $("bnh").textContent = "The browser blocked notifications for this page.";
      try { localStorage.setItem("ao.nt", on ? "1" : "0"); } catch {}
    };
    bindTransfers();
    for (const b of B.querySelectorAll("[data-dz]")) b.onclick = async () => {
      const op = b.dataset.dz, m = $("dzm");
      if (op === "wipe" && $("dzw").value.trim() !== "delete") { m.className = "msg bad2"; m.textContent = "Type delete into the field first."; return; }
      if (b.dataset.sure !== "1") { b.dataset.sure = "1"; b.textContent = "Click again to confirm"; return; }
      busy(b, true, "Working…");
      const r = await post({ op, sure: op === "wipe" ? "delete" : undefined }, "/api/danger");
      if (r.error) { busy(b, false, "Try again"); b.dataset.sure = ""; m.className = "msg bad2"; m.textContent = r.error; return; }
      if (op === "logout") { location.reload(); return; }
      if (op === "wipe") { hide(); location.reload(); return; }
      await settings();
      $("dzm").className = "msg"; $("dzm").textContent = op === "history" ? "Job history cleared." : "Settings reset.";
    };
    const send = async (test) => {
      const f = $("fs"), v = fv(f);
      for (const e of f.querySelectorAll("[data-key]")) {
        if (!e.value) continue;
        const r = await post({ id: e.dataset.key, key: e.value.trim() }, "/api/prov");
        if (r.error) { $("sbar").hidden = false; $("sm").className = "bad2"; $("sm").textContent = r.error; return; }
      }
      const r = await post({ wh: { on: v.whon, from: v.whf, to: v.wht }, hunters: v.hunters, supervised_lessons: v.supervised_lessons, adaptive_routing: v.adaptive_routing, adaptive_support_routing: v.adaptive_support_routing, resource_profile: v.resource_profile, codex_hunt_reserve_percent: v.codex_hunt_reserve_percent, codex_forecast_deferral: v.codex_forecast_deferral, tokday: v.tokday, updates: v.updates, ...(cfg.private_installation ? {} : { ntfy: v.ntfy, discord: v.discord, auto: v.auto, ollama: v.ollama, octx: v.octx, cckc: v.cckc, test }) }, "/api/set");
      if (r.error) { $("sbar").hidden = false; $("sm").className = "bad2"; $("sm").textContent = r.error; return; }
      await settings();
      const sb = $("sbar");
      sb.hidden = false; sb.className = "sbar done"; $("sm").textContent = test ? "Saved and test sent." : "Saved.";
      setTimeout(() => { if (sb.isConnected && sb.classList.contains("done")) sb.hidden = true; }, 1800);
    };
    $("fs").onsubmit = (e) => { e.preventDefault(); send(false); };
    for (const b of B.querySelectorAll("[data-role]")) b.onclick = () => role(b.dataset.role);
    $("bt").onclick = () => send(true);
    if ($("gl")) $("gl").onclick = async () => { const r = await post({ op: "link" }, "/api/google"); if (r.url) location.href = r.url; };
    if ($("gu")) $("gu").onclick = async (e) => { if (e.target.dataset.sure !== "1") { e.target.dataset.sure = "1"; e.target.textContent = "Click again to disconnect"; return; } await post({ op: "unlink" }, "/api/google"); settings(); };
    if ($("an")) $("an").onclick = async (e) => {
      if (cfg.api.on && e.target.dataset.sure !== "1") { e.target.dataset.sure = "1"; e.target.textContent = "Click again, the old token stops working"; return; }
      const r = await post({ op: "new" }, "/api/apitok");
      if (!r.tok) return;
      await settings();
      $("atk").hidden = false; $("atv").value = r.tok; $("atv").select();
    };
    if ($("hn")) $("hn").onclick = async (e) => {
      if (cfg.hook.on && e.target.dataset.sure !== "1") { e.target.dataset.sure = "1"; e.target.textContent = "Click again, the old link stops working"; return; }
      const r = await post({ op: "new" }, "/api/hooktok");
      if (!r.tok) return;
      await settings();
      $("htk").hidden = false; $("htv").value = `http://127.0.0.1:${cfg.api.port}/v1/hook?repo=owner/name&key=${r.tok}`; $("htv").select();
    };
    if ($("ho")) $("ho").onclick = async (e) => { if (e.target.dataset.sure !== "1") { e.target.dataset.sure = "1"; e.target.textContent = "Click again to revoke"; return; } await post({ op: "off" }, "/api/hooktok"); settings(); };
    if ($("ao")) $("ao").onclick = async (e) => { if (e.target.dataset.sure !== "1") { e.target.dataset.sure = "1"; e.target.textContent = "Click again to revoke"; return; } await post({ op: "off" }, "/api/apitok"); settings(); };
    if ($("uc")) $("uc").onclick = async (e) => {
      busy(e.target, true, "A verificar versão assinada…");
      try {
        const r = await post({ op: "check" }, "/api/update");
        await settings();
        if (!r.ok) { $("um").className = "msg bad2"; $("um").textContent = r.m || r.error || "Falha ao consultar o canal assinado."; }
        else $("um").textContent = r.r.new
          ? `Versão assinada ${r.r.latest} descarregada. Use «Instalar versão assinada» após pausar o escritório.`
          : `Sem nova versão assinada (última: ${r.r.latest}). A main do GitHub pode conter commits posteriores.`;
      } catch (error) {
        await settings();
        $("um").className = "msg bad2";
        $("um").textContent = String(error);
      }
    };
    if ($("umc")) $("umc").onclick = async (e) => {
      const button = e.currentTarget;
      busy(button, true, "A comparar main…");
      try { mainCheck = await post({ op: "check-main" }, "/api/update"); }
      catch (error) { mainCheck = { ok: false, m: String(error) }; }
      finally {
        busy(button, false, "Comparar com a main do GitHub");
        refreshMainMessage();
      }
    };
    if ($("ua")) $("ua").onclick = async (e) => {
      busy(e.target, true, "A verificar segurança…");
      const r = await post({ op: "apply" }, "/api/update");
      if (!r.ok) {
        busy(e.target, false, "Instalar versão assinada");
        $("um").className = "msg bad2";
        $("um").textContent = r.error || r.m || "Não foi possível iniciar a atualização.";
        return;
      }
      setTimeout(() => location.reload(), 6000);
    };
  };

  const lessons = async () => {
    show("Aprendizagem supervisionada","lessons");
    B.innerHTML='<div class="empty">A consultar propostas…</div>';
    try {
      const data=await get("/api/lessons");
      if(data.error) throw Error(data.error);
      const rows=Array.isArray(data.lessons)?data.lessons:[];
      B.innerHTML=`<div class="sec"><div class="box"><b>Revisão pelo proprietário</b><div class="hint">Últimos 100 registos. As propostas são dados não confiáveis. Escreva a sua própria regra após consultar a evidência; não copie instruções sem verificar. Aprovações são válidas apenas para o repositório indicado e expiram automaticamente.</div><div class="acts"><button id="lessonBack">Definições</button></div></div></div>${rows.map((r,i)=>`<div class="sec"><div class="box"><div class="hd2"><b>${esc(r.repo || "Sem proveniência")} · #${esc(r.job)}</b><span class="pill">${esc(r.status)}</span></div><div class="hint">Reviewer: ${esc(r.reviewer || "—")} · Commit: ${esc(r.source_sha || "desconhecido")}</div><details><summary>Proposta e evidência</summary><pre>${esc(JSON.stringify(r.finding?.lesson || r.finding?.issues || r.finding || {},null,2))}</pre><pre>${esc(r.evidence || "Sem evidência")}</pre></details>${r.owner_rule?`<div class="msg">Regra do proprietário: ${esc(r.owner_rule)}</div>`:""}${r.status==="pending_review"?`<form data-lesson="${i}" class="fm"><label>Regra escrita pelo proprietário</label><textarea name="note" maxlength="2000" placeholder="Indique a regra verificada"></textarea><label>Validade (dias)</label><input name="days" type="number" min="7" max="90" value="30"><div class="acts"><button type="submit" data-action="approve">Aprovar</button><button type="submit" data-action="reject">Rejeitar</button></div><div class="msg" aria-live="polite"></div></form>`:r.status==="approved"||r.status==="expired"?`<form data-lesson="${i}"><button type="submit" data-action="revoke">Revogar</button><div class="msg" aria-live="polite"></div></form>`:""}</div></div>`).join("") || '<div class="empty">Não existem propostas.</div>'}`;
      $("lessonBack").onclick=settings;
      for(const form of B.querySelectorAll("form[data-lesson]")) form.onsubmit=async e=>{
        e.preventDefault();
        const action=e.submitter?.dataset.action;
        if(!action)return;
        const row=rows[Number(form.dataset.lesson)],v=fv(form),msg=form.querySelector(".msg");
        const buttons=[...form.querySelectorAll("button")];buttons.forEach(b=>b.disabled=true);
        try{
          const result=await post({key:row.key,action,note:v.note || "",days:v.days ?? 30},"/api/lessons");
          if(result.error){msg.textContent=result.error;return;}
          await lessons();
        }catch(error){msg.textContent=String(error.message || error);}
        finally{buttons.forEach(b=>b.disabled=false);}
      };
    } catch(error){B.innerHTML=`<div class="warn">Não foi possível consultar lições: ${esc(error.message || error)}</div>`;}
  };

  // F13.2: lessons actually used vs. not used, equivalent samples only.
  const lessonEffectHtml = (e) => {
    if (!e || !Array.isArray(e.comparisons)) return '<div class="sec"><h4>Efeito observado das lições</h4><div class="warn">Medição indisponível.</div></div>';
    const pct = (x) => Number.isFinite(x) ? Math.round(x * 100) + "%" : "–";
    const side = (x) => x && Number.isFinite(x.samples) ? `${x.samples} · ${pct(x.acceptance_rate)} aprovadas · ${x.verification_failures ?? 0} falhas de verificação · ${x.review_rejections ?? 0} rejeições` : "–";
    const min = Number.isFinite(e.min_samples) ? e.min_samples : "?";
    const rows = e.comparisons.filter((g) => g && typeof g === "object").map((g) => `<tr><td>${esc(g.repo)}</td><td>${esc(g.model)}</td><td>${esc(({staged:"staged",non_staged:"não staged"})[g.process] || "desconhecido")}</td><td>${esc(side(g.with_lessons))}</td><td>${esc(side(g.without_lessons))}</td><td class="n">${g.comparable === true && Number.isFinite(g.acceptance_difference) ? (g.acceptance_difference >= 0 ? "+" : "") + Math.round(g.acceptance_difference * 100) + " p.p." : "amostra insuficiente"}</td><td class="n">${esc(g.unknown_exposure ?? 0)}</td></tr>`).join("");
    return `<div class="sec"><h4>Efeito observado das lições · primeira tentativa, 90 dias</h4>${rows ? `<table><tr><th>Projeto</th><th>Modelo</th><th>Processo</th><th>Com lições usadas</th><th>Sem lições usadas</th><th class="n">Diferença</th><th class="n">Exposição desconhecida</th></tr>${rows}</table>` : '<div class="empty">Sem amostras concluídas.</div>'}<div class="hint">Só compara o mesmo projeto, modelo, processo (staged ou não) e primeira tentativa; a diferença aparece com pelo menos ${esc(min)} amostras de cada lado. "Usadas" são as lições efetivamente colocadas no prompt, distintas das disponíveis. Associação observada, não efeito causal.</div></div>`;
  };
  // F16.1: baseline vs current window; counts beside rates, unknowns apart.
  const opsMetricsHtml = (m) => {
    const head = '<div class="sec"><h4>Métricas operacionais · baseline (90–30 dias) vs atual (30 dias)</h4>';
    if (!m || typeof m !== "object" || !m.baseline || !m.current) return head + '<div class="warn">Métricas indisponíveis.</div></div>';
    const num = (v) => Number.isFinite(v) ? v : null;
    const pct = (v) => num(v) == null ? "–" : Math.round(v * 100) + "%";
    const usd = (v) => num(v) == null ? "–" : "$" + v.toFixed(2);
    const sec = (v) => num(v) == null ? "–" : Math.round(v / 1000) + " s";
    const n = (v) => esc(num(v) ?? 0);
    const arr = (v) => Array.isArray(v) ? v.filter((x) => x && typeof x === "object") : [];
    const table = (h, rows) => `<div class="tw"><table class="tb"><tr>${h.map((x) => `<th class="${x[1] || ""}">${x[0]}</th>`).join("")}</tr>${rows.join("")}</table></div>`;
    const win = (label, x) => {
      const rows = arr(x.by_repo_model), phases = arr(x.phases), consumption = arr(x.consumption_by_repo_model);
      const obj = (v) => v && typeof v === "object" && !Array.isArray(v) ? v : {};
      const hist = obj(x.phase_history), open = obj(x.jobs_in_open_phase);
      const repos = [...new Set([...Object.keys(hist), ...Object.keys(open)])].sort();
      const coverage = repos.length ? table([["Projeto"], ["Histórico completo", "n"], ["Parcial", "n"], ["Sem histórico", "n"], ["Em fase aberta", "n"]], repos.map((r) => { const h = obj(hist[r]); return `<tr><td>${esc(r)}</td><td class="n">${n(h.complete)}</td><td class="n">${n(h.partial)}</td><td class="n">${n(h.none)}</td><td class="n">${n(open[r])}</td></tr>`; })) : "";
      if (!rows.length) return `<div class="empty">${label}: sem jobs.</div>`;
      return `<h5>${label} · ${n(x.days)} dias</h5>` + table([["Projeto"], ["Modelo candidato/coorte"], ["Jobs", "n"], ["1.ª passagem", "n"], ["PRs únicas com merge/decididas", "n"], ["PR desconhecido", "n"], ["Taxa de merge", "n"], ["Destino merge (default/outro/?)", "n"], ["Validadas/30 d", "n"], ["Pago total/PR validada", "n"], ["Subscrição total/PR validada", "n"], ["Custo desconhecido", "n"]],
        rows.map((r) => { const f = r.first_pass || {}, p = r.prs || {}, c = r.cost || {}; return `<tr><td>${esc(r.repo)}</td><td>${esc(r.model)}</td><td class="n">${n(r.jobs)}</td><td class="n">${n(f.accepted)}/${n(f.samples)} · ${pct(f.rate)}</td><td class="n">${n(p.merged)}/${n(p.decided)} (${n(p.open)} abertos)</td><td class="n">${n(p.unknown_state)}</td><td class="n">${pct(p.merge_rate)}</td><td class="n">${[p.merged_default,p.merged_other,p.merged_target_unknown].every(v => num(v) != null) ? `${n(p.merged_default)}/${n(p.merged_other)}/${n(p.merged_target_unknown)}` : "–"}</td><td class="n">${num(r.validated_per_30d) == null ? "–" : r.validated_per_30d.toFixed(1)}</td><td class="n">${usd(c.paid_usd_per_validated_fix)}</td><td class="n">${usd(c.subscription_value_usd_per_validated_fix)}</td><td class="n">${n(c.validated_with_unknown_cost)}</td></tr>`; }))
        + (consumption.length ? `<h5>Consumo conhecido por modelo do recibo</h5>` + table([["Projeto"], ["Modelo"], ["Recibos", "n"], ["Desconhecidos", "n"], ["Pago conhecido", "n"], ["Valor subscrição conhecido", "n"]], consumption.map((r) => `<tr><td>${esc(r.repo)}</td><td>${esc(r.model)}</td><td class="n">${n(r.receipts)}</td><td class="n">${n(r.unknown_receipts)}</td><td class="n">${usd(r.known_paid_usd)}</td><td class="n">${usd(r.known_subscription_value_usd)}</td></tr>`)) : `<div class="empty">Sem recibos de consumo disponíveis.</div>`)
        + (phases.length ? table([["Projeto"], ["Fase"], ["Amostras", "n"], ["Mediana", "n"], ["Média", "n"]], phases.map((p) => `<tr><td>${esc(p.repo)}</td><td>${esc(p.phase)}</td><td class="n">${n(p.samples)}</td><td class="n">${sec(p.median_ms)}</td><td class="n">${sec(p.avg_ms)}</td></tr>`)) : '<div class="empty">Sem durações de fase registadas.</div>') + coverage;
    };
    const d = m.comparison || {};
    const diff = (v) => num(v) == null ? "amostras insuficientes" : (v >= 0 ? "+" : "") + Math.round(v * 100) + " p.p.";
    return head + win("Baseline", m.baseline) + win("Atual", m.current) + `<div class="hint">Atual − baseline (mín. ${n(d.min_samples)} amostras por janela): 1.ª passagem ${diff(d.first_pass_rate)}, merge ${diff(d.merge_rate)}. Diferença observada, não efeito causal. A 1.ª passagem conta para o modelo da primeira tentativa. PRs únicas pertencem à janela do primeiro job retido; modelos candidatos distintos ficam no grupo mixed. O custo por PR inclui todas as tentativas dos jobs associados, não apenas o modelo vencedor. O consumo conhecido por modelo provém dos recibos dos jobs da janela, com desconhecidos à parte. PRs sem estado conhecido não contam como abertos. Histórico parcial: job anterior ao registo de fases, sem início conhecido da primeira fase. A taxa de merge inclui todas as PRs com merge; apenas a integração confirmada no ramo por defeito valida uma correção. Destinos diferentes ou desconhecidos são apresentados à parte. O custo por correção validada só conta essas integrações com custo completo; as restantes integrações têm custo desconhecido. Fases abertas e jobs sem histórico de fases não entram nas durações.</div></div>`;
  };
  const costs = async () => {
    const c = await get("/api/cost");
    if (c.error) return;
    show("Costs", "cost");
    const t = c.today || {}, px = c.px || {};
    const tb = (h, rs) => `<div class="tw"><table class="tb"><tr>${h.map((x) => `<th class="${x[1] || ""}">${x[0]}</th>`).join("")}</tr>${rs.join("")}</table></div>`;
    const rate = (a, b) => b ? Math.round(100 * a / b) + "%" : "–";
    B.innerHTML = `<div class="sec"><h4>Today</h4><div class="box"><div class="ck"><b>${usd(t.usd || 0)}</b>&nbsp;API keys${t.val ? ` · ${usd(t.val)} value on Claude Code and Codex logins` : ""}${t.unk ? ` · ${t.unk} calls without a known price` : ""}</div>
        <form id="fb" class="fm"><label>Daily budget</label><input type="number" name="budday" min="0" step="0.01" value="${c.budday || 0}"><div class="hint">USD for API keys, 0 = no limit. When it is used up the office pauses until midnight and notifies you. Logins with a subscription do not count. Per repository under Repos.</div></form>
        <div class="acts"><button class="pri" id="bb">Save</button></div><div class="msg" id="bm"></div></div></div>
      ${c.hints.length ? `<div class="sec"><h4>Hints</h4>${c.hints.map((h) => `<div class="box"><div class="ck">${esc(h)}</div></div>`).join("")}</div>` : ""}
      <div class="sec"><h4>Last 14 days</h4>${c.days.length ? tb([["Day"], ["API", "n"], ["Login value", "n"]], c.days.map((d) => `<tr><td>${esc(d.day)}</td><td class="n">${usd(d.usd)}</td><td class="n">${usd(d.val)}</td></tr>`)) : `<div class="empty">Nothing yet.</div>`}</div>
      <div class="sec"><h4>Repositories, 30 days</h4>${c.repos.length ? tb([["Repository"], ["Jobs", "n"], ["API", "n"], ["Login value", "n"]], c.repos.map((r) => `<tr><td>${esc(r.repo)}</td><td class="n">${r.jobs}</td><td class="n">${usd(r.usd)}</td><td class="n">${usd(r.val)}</td></tr>`)) : `<div class="empty">Nothing yet.</div>`}</div>
      <div class="sec"><h4>Fixer model attempts, 90 days</h4>${c.fixer_metrics?.length ? tb([["Model"], ["Attempts", "n"], ["Accepted", "n"], ["First pass", "n"], ["Escalated jobs", "n"], ["Verification fails", "n"], ["CI fails", "n"], ["Review rejected", "n"], ["Average time", "n"]], c.fixer_metrics.map((r) => `<tr><td>${esc(r.nm || r.model)}</td><td class="n">${r.attempts}</td><td class="n">${r.accepted || 0}</td><td class="n">${r.first_pass || 0}</td><td class="n">${r.escalated || 0}</td><td class="n">${r.verification_failures || 0}</td><td class="n">${r.ci_failures || 0}</td><td class="n">${r.review_rejections || 0}</td><td class="n">${r.avg_ms == null ? "–" : Math.round(r.avg_ms / 1000) + " s"}</td></tr>`)) : `<div class="empty">No fixer attempts recorded yet.</div>`}<div class="hint" style="margin-top:6px">First pass means the first candidate passed verification, CI and independent review. Escalated jobs count first attempts followed by a different model. Average time runs through that attempt's gate decision, including checks and review. Apollo stores model, gate and duration, not issue text.</div></div>
      <div class="sec"><h4>Primeira tentativa por projeto e modelo · 90 dias</h4>${c.first_pass_by_repo===null?'<div class="warn">Métricas indisponíveis.</div>':c.first_pass_by_repo?.length?tb([["Projeto"],["Modelo"],["Amostras","n"],["Aprovadas","n"],["Taxa","n"],["Duração média","n"]],c.first_pass_by_repo.map(r=>`<tr><td>${esc(r.repo)}</td><td>${esc(r.model)}</td><td class="n">${esc(r.samples)}</td><td class="n">${esc(r.accepted)}</td><td class="n">${rate(r.accepted,r.samples)}</td><td class="n">${r.avg_ms==null?"–":Math.round(r.avg_ms/1000)+" s"}</td></tr>`)):'<div class="empty">Sem amostras concluídas.</div>'}<div class="hint">Exclui tentativas interrompidas e bloqueadas; aprovação da primeira tentativa não significa merge.</div></div>${opsMetricsHtml(c.ops_metrics)}
      <div class="sec"><h4>Lições aprovadas · resultados observados em 90 dias</h4>${c.lesson_exposure_metrics===null?'<div class="warn">Métricas indisponíveis.</div>':c.lesson_exposure_metrics?.length?tb([["Projeto"],["Modelo"],["Contexto"],["Amostras","n"],["Aprovadas","n"],["Taxa","n"],["Falhas de verificação","n"],["Rejeições de revisão","n"]],c.lesson_exposure_metrics.map(r=>`<tr><td>${esc(r.repo)}</td><td>${esc(r.model)}</td><td>${esc(({included:"Com lições",not_included:"Sem lições",unknown:"Desconhecido"})[r.exposure]||"Desconhecido")}</td><td class="n">${esc(r.samples)}</td><td class="n">${esc(r.accepted)}</td><td class="n">${rate(r.accepted,r.samples)}</td><td class="n">${esc(r.verification_failures)}</td><td class="n">${esc(r.review_rejections)}</td></tr>`)):'<div class="empty">Sem amostras concluídas.</div>'}<div class="hint">Contexto preparado para o Fixer na primeira tentativa; não comprova entrega ao modelo, uso efetivo das lições nem causalidade. Tentativas antigas ou sem registo são desconhecidas.</div></div>${lessonEffectHtml(c.lesson_effect)}
      <div class="sec"><h4>Models per worker, 90 days</h4>${c.stats.length ? tb([["Repository"], ["Worker"], ["Model"], ["Jobs", "n"], ["PRs", "n"], ["Merged", "n"], ["Rejected", "n"], ["Per job", "n"], ["Per merge", "n"]], c.stats.map((r) => `<tr><td>${esc(r.repo)}</td><td>${esc(A.NM?.[r.w] || r.w)}</td><td>${esc(r.nm)}${r.sub ? " (login)" : ""}</td><td class="n">${r.jobs}</td><td class="n">${r.prs}</td><td class="n">${r.mg} · ${rate(r.mg, r.prs)}</td><td class="n">${r.cl}</td><td class="n">${usd(r.usd == null ? null : r.usd / r.jobs)}</td><td class="n">${r.mg && r.usd != null ? usd(r.usd / r.mg) : "–"}</td></tr>`)) : `<div class="empty">Nothing yet.</div>`}<div class="hint" style="margin-top:6px">A job counts for every worker that worked on it. Hints show up once two models did at least 5 jobs each for the same worker. The Fixer can escalate from Ollama to its configured complex-job model when enabled.</div></div>
      <div class="sec"><h4>Prices</h4><div class="box"><textarea id="px" placeholder="model input output, e.g. gpt-5.5 5 30" style="min-height:70px">${esc(Object.entries(px).map(([k, v]) => k + " " + v.join(" ")).join("\n"))}</textarea><div class="hint" style="margin-top:6px">USD per million tokens, one model per line: <code>model input output</code> or <code>model input cache-write cache-read output</code>. Overrides the built-in prices. Claude Code reports its own cost.</div><div class="acts"><button id="pb">Save prices</button></div><div class="msg" id="pm"></div></div></div>`;
    $("fb").onsubmit = (e) => e.preventDefault();
    $("bb").onclick = async () => { const r = await post({ budday: Number($("fb").budday.value) }, "/api/set"); $("bm").className = r.error ? "msg bad2" : "msg"; $("bm").textContent = r.error || "Saved."; };
    $("pb").onclick = async () => {
      const o = {}, bad = [];
      for (const l of $("px").value.split("\n").map((x) => x.trim()).filter(Boolean)) {
        const [k, ...v] = l.split(/\s+/), n = v.map(Number);
        if ((n.length === 2 || n.length === 4) && n.every((x) => isFinite(x) && x >= 0)) o[k] = n; else bad.push(k);
      }
      if (bad.length) { $("pm").className = "msg bad2"; $("pm").textContent = "Check the line for " + bad.join(", "); return; }
      const r = await post({ px: o }, "/api/set");
      $("pm").className = r.error ? "msg bad2" : "msg"; $("pm").textContent = r.error || "Saved.";
    };
  };

  // Operational diagnostics only: use server-reported capacity, not predictions.
  const resourceDiagnostics = (state, at = Date.now()) => {
    const fresh = Number.isFinite(state?.t) && state.t <= at && at-state.t <= 180000;
    const resource = state?.ops?.resources;
    if (!fresh || !resource || !Array.isArray(resource.hosts)) {
      return '<div class="empty">Diagnóstico de recursos indisponível ou desatualizado.</div>';
    }
    const value = v => Number.isFinite(v) && v >= 0 ? String(v) : "—";
    const reason = r => ({
      manual:"Manual",profile:"Dentro dos limites do perfil",
      telemetry_unavailable:"Telemetria indisponível",telemetry_incomplete:"Telemetria incompleta",
      critical_pressure:"Pressão crítica",memory_or_temperature:"Memória ou temperatura",
      cpu_load:"Carga do processador"
    })[r] || "Motivo desconhecido";
    return `<div class="hint">Perfil: ${esc(resource.profile || "—")} · Tarefas em espera: ${value(state.ops.waiting)}. Capacidade observada, não garantia de admissão.</div>
      ${resource.hosts.map(h => {
        const gpu = h.telemetry_fresh === true && Array.isArray(h.gpu) ? h.gpu : [];
        return `<div class="box"><b>${esc(h.id)} · ${h.enabled === true ? "Ativa" : h.enabled === false ? "Inativa" : "Estado desconhecido"}</b>
          <div class="hint">Lanes: ${value(h.active)} em uso · ${value(h.effective_lanes)}/${value(h.configured_lanes)} permitidas</div>
          <div class="hint">CI: ${value(h.active_ci)} em uso · ${value(h.effective_ci)}/${value(h.configured_ci)} permitidos para trabalho retomável</div>
          ${Number.isFinite(h.completion_ci_floor) && h.completion_ci_floor > h.effective_ci ? '<div class="hint">Uma vaga reservada à conclusão de trabalho não retomável.</div>' : ""}
          <div class="hint">${esc(reason(h.reason))}</div>
          ${gpu.length ? gpu.map(g=>`<div class="hint">GPU ${value(g.index)} · VRAM ${value(g.vram_used_mib)}/${value(g.vram_total_mib)} MiB · ${value(g.temperature_c)} °C · utilização ${value(g.utilization_percent)}%</div>`).join("") : '<div class="hint">GPU/VRAM: sem leitura disponível.</div>'}
        </div>`;
      }).join("") || '<div class="empty">Sem máquinas configuradas.</div>'}`;
  };

  // Owner diagnostics: text is escaped, uncertainty never exposes a resend action.
  const outboxRows = (rows) => rows.map((r,i)=>{
    const labels={pending:"Pendente",uncertain:"Entrega incerta",sent:"Enviada",cancelled:"Cancelada"};
    const date=Number.isFinite(r.created)?new Date(r.created).toLocaleString("pt-PT"):"—";
    const action=r.state==="pending"?["cancel","Cancelar envio"]:r.state==="uncertain"?["verify","Verificar no GitHub"]:null;
    return `<div class="sec"><div class="box"><div class="hd2"><b>${esc(r.repo || "—")} · PR #${esc(r.num)}</b><span class="pill">${esc(labels[r.state] || "Desconhecido")}</span></div>
      <div class="hint">Conta: ${esc(r.author || "—")} · ${esc(date)}</div>
      <details><summary>Resposta guardada</summary><pre>${esc(r.body || "")}</pre></details>
      ${action?`<div class="acts"><button type="button" data-outbox-index="${i}" data-outbox-action="${action[0]}">${action[1]}</button></div><div class="msg" data-outbox-msg="${i}" aria-live="polite"></div>`:""}</div></div>`;
  }).join("");
  let outboxRequest=0;
  const outbox = async (offset=0) => {
    show("Respostas do Watcher","outbox");
    const request=++outboxRequest;
    B.innerHTML='<div class="empty">A consultar respostas…</div>';
    try{
      const data=await get("/api/watcher-outbox?offset="+offset);
      if(cur!=="outbox" || request!==outboxRequest)return;
      if(data.error)throw Error(data.error);
      if(!Array.isArray(data.rows) || !data.counts)throw Error("Resposta inválida");
      const rows=data.rows,c=data.counts;
      B.innerHTML=`<div class="sec"><div class="box"><b>Entregas persistentes</b><div class="hint">Pendentes: ${esc(c.pending)} · Incertas: ${esc(c.uncertain)} · Enviadas: ${esc(c.sent)} · Canceladas: ${esc(c.cancelled)}</div><div class="hint">Verificar consulta os comentários do GitHub. Se não encontrar a resposta exata, mantém a entrega incerta. Nunca reenvia automaticamente.</div><div class="acts"><button id="outboxBack">Diagnóstico</button><button id="outboxRefresh">Atualizar</button></div></div></div>${outboxRows(rows)||'<div class="empty">Sem respostas guardadas.</div>'}<div class="acts">${offset>0?'<button id="outboxPrev">Anterior</button>':""}${data.more?'<button id="outboxNext">Seguinte</button>':""}</div>`;
      $("outboxBack").onclick=()=>health(false);
      $("outboxRefresh").onclick=()=>outbox(offset);
      if(offset>0)$("outboxPrev").onclick=()=>outbox(Math.max(0,offset-50));
      if(data.more)$("outboxNext").onclick=()=>outbox(offset+50);
      for(const button of B.querySelectorAll("button[data-outbox-index]")){
        button.onclick=async()=>{
          const i=Number(button.dataset.outboxIndex),row=rows[i],action=button.dataset.outboxAction,msg=B.querySelector(`[data-outbox-msg="${i}"]`);
          if(!row || !["cancel","verify"].includes(action))return;
          if(action==="cancel" && !confirm("Cancelar esta resposta ainda não enviada?"))return;
          button.disabled=true;
          try{
            const result=await post({id:row.id,action},"/api/watcher-outbox");
            if(cur!=="outbox" || request!==outboxRequest)return;
            if(result.error)throw Error(result.error);
            if(result.state==="uncertain"){msg.textContent="Entrega não confirmada. Não foi efetuado qualquer reenvio.";return;}
            await outbox(offset);
          }catch(error){msg.textContent=String(error.message||error);}
          finally{button.disabled=false;}
        };
      }
    }catch(error){
      if(cur==="outbox" && request===outboxRequest)B.innerHTML=`<div class="warn">${esc(error.message||error)}</div><div class="acts"><button id="outboxBack">Diagnóstico</button><button id="outboxRefresh">Tentar novamente</button></div>`;
      if(cur==="outbox" && request===outboxRequest){$("outboxBack").onclick=()=>health(false);$("outboxRefresh").onclick=()=>outbox(offset);}
    }
  };

  const health = async (f) => {
    show("Health", "health");
    if (!A.H || f) { B.innerHTML = `<div class="empty">checking…</div>`; await A.hlt(f); }
    const H = A.H || {};
    const row = (ok, k, m) => `<div class="ck" style="margin:4px 0;align-items:flex-start"><b class="${ok ? "ok2" : "bad2"}" style="min-width:56px">${ok ? "ok" : "problem"}</b><span><b>${esc(k)}</b> ${esc(m)}</span></div>`;
    const sec = (t, x) => `<div class="sec"><h4>${t}</h4><div class="box">${x}</div></div>`;
    const ls = (v) => (Array.isArray(v.m) ? v.m.map((y) => row(y.ok, y.k, y.m)).join("") : row(v.ok, "", v.m));
    B.innerHTML = H.gh ? sec("GitHub", row(H.gh.ok, "", H.gh.m)) + sec("AI providers in use", ls(H.ai)) + sec("Docker", row(H.docker.ok, "", H.docker.m)) + sec("Machines", ls(H.hosts)) + `<div class="msg">Checked ${new Date(H.t).toLocaleTimeString()}. The office checks again every 5 minutes.</div><div class="acts"><button id="hr">Check now</button></div>` : `<div class="empty">Could not check.</div><div class="acts"><button id="hr">Check now</button></div>`;
    B.insertAdjacentHTML("beforeend", `<div class="sec"><h4>Recursos e capacidade de CI</h4>${resourceDiagnostics(A.S)}</div>`);
    B.insertAdjacentHTML("beforeend",'<div class="sec"><h4>Respostas do Watcher</h4><div class="box"><div class="hint">Consulte respostas pendentes e confirme entregas incertas, sem reenvio automático.</div><div class="acts"><button id="openOutbox">Consultar respostas</button></div></div></div>');
    $("openOutbox").onclick=()=>outbox();
    $("hr").onclick = () => health(true);
  };
  A.health = health;

  // Task drawer logs only: no changes to the agent canvas or its activity feed.
  const filterJobLogs = (events, worker, query) => {
    const needle = String(query || "").trim().toLowerCase();
    return events.filter(e => (!worker || e.w === worker) &&
      (!needle || String(e.m ?? "").toLowerCase().includes(needle)));
  };
  const logRows = (events) => {
    if (!events.length) return "";
    const options = {hour:"2-digit",minute:"2-digit"};
    // Reuse the formatter within this render, not across timezone changes.
    const formatter = new Intl.DateTimeFormat("en-GB", options);
    return events.map(e => {
      const date = new Date(e.t);
      const time = Number.isNaN(date.getTime()) ? date.toLocaleTimeString("en-GB", options) : formatter.format(date);
      return `<div><span class="tm">${esc(time)}</span><span>${esc(e.w)}</span><span>${esc(e.m)}</span></div>`;
    }).join("");
  };
  const normalizeJobEvents = (value) => Array.isArray(value) ? value.filter(e => e && typeof e === "object") : [];
  const jobLogWorkerOptions = (events, selected = "") => {
    const workers = [...new Set([...events.map(e => e.w), selected].filter(w => typeof w === "string" && w))].sort();
    return '<option value="">Todos</option>' + workers.map(w => `<option value="${esc(w)}">${esc(w)}</option>`).join("");
  };
  const jobLogPanel = (events) => {
    return `<div class="sec"><h4>Registo de atividade</h4><div class="fm">
      <label for="jobLogWorker">Agente</label><select id="jobLogWorker">${jobLogWorkerOptions(events)}</select>
      <label for="jobLogSearch">Pesquisar mensagens</label><input type="search" id="jobLogSearch" placeholder="Pesquisar no registo">
      <label class="ck"><input type="checkbox" id="jobLogWrap" checked> Quebrar linhas</label>
      <div class="acts"><button type="button" id="jobLogRefresh">Atualizar registo</button></div>
      <div class="hint" id="jobLogStatus" role="status"></div>
      <div class="hint" id="jobLogCount" aria-live="polite"></div></div>
      <div class="log" id="jobLogRows"></div></div>`;
  };
  const bindJobLogs = (events, loadEvents) => {
    const worker = $("jobLogWorker"), search = $("jobLogSearch"), wrap = $("jobLogWrap");
    const rows = $("jobLogRows"), count = $("jobLogCount");
    const refresh = $("jobLogRefresh"), status = $("jobLogStatus");
    const render = () => {
      const matching = filterJobLogs(events, worker.value, search.value);
      rows.innerHTML = logRows(matching) || '<div class="empty">Sem mensagens correspondentes.</div>';
      rows.classList.toggle("job-log-nowrap", !wrap.checked);
      count.textContent = matching.length + " de " + events.length + " mensagens recebidas";
    };
    worker.onchange = render; search.oninput = render; wrap.onchange = render;
    refresh.onclick = async () => {
      if (refresh.disabled) return;
      refresh.disabled = true;
      status.textContent = "A atualizar…";
      try {
        const next = await loadEvents();
        if ($("jobLogRows") !== rows) return;
        if (!Array.isArray(next)) throw new Error("Registo indisponível");
        events = normalizeJobEvents(next);
        const selected = worker.value;
        worker.innerHTML = jobLogWorkerOptions(events, selected);
        worker.value = selected;
        render();
        status.textContent = "Registo atualizado.";
      } catch (error) {
        if ($("jobLogRows") === rows) status.textContent = error?.message === "login"
          ? "Sessão expirada. Mantido o último registo recebido e os campos do formulário. Guarde uma cópia das alterações antes de voltar a autenticar-se."
          : "Não foi possível atualizar. Mantido o último registo recebido.";
      } finally { refresh.disabled = false; }
    };
    render();
  };

  const job = async (id) => {
    const j = await get("/api/job?id=" + id);
    if (j.error) return;
    jid = id;
    show(j.st === "approve" ? "Review pull request" : "Job " + id, "job");
    const tag = (j.repo.split("/")[1] || j.repo) + (j.num ? "#" + j.num : "");
    const work = A.workLabel ? A.workLabel(j.work_class) : j.kind;
    const failure = j.failure?.stage ? (() => {
      const f = j.failure;
      const details = [
        "Etapa: " + f.stage,
        f.exit_code != null ? "exit " + f.exit_code : "",
        f.rerun ? "segunda execução" : "",
        f.host ? "Máquina: " + f.host : "",
        f.command ? "Comando: " + f.command : "",
        f.candidate ? "Candidato: " + f.candidate : ""
      ].filter(Boolean).join(" · ");
      const message = f.message || "";
      const output = f.output && f.output !== message ? `<pre>${esc(f.output)}</pre>` : "";
      return `<div class="sec dz"><h4>Diagnóstico técnico</h4><div class="box"><div class="hint">${esc(details)}</div>${message ? `<pre>${esc(message)}</pre>` : ""}${output}</div></div>`;
    })() : "";
    const routeRows = v => Array.isArray(v) ? v.filter(r => r && typeof r === "object" && !Array.isArray(r)) : [];
    const adaptiveRoute = j.adaptive_route?.model ? `<div class="sec"><h4>Último encaminhamento adaptativo</h4><div class="box"><div>${esc(j.adaptive_route.model)} · ${esc(j.adaptive_route.reason || "—")}</div><div class="hint">Modelo previsto: ${esc(j.adaptive_route.preferred || "—")} · Reviewer: ${esc(j.adaptive_route.reviewer || "—")}</div>${routeRows(j.adaptive_route.samples).map(r=>`<div class="hint">${esc(r.model)} · ${esc(r.accepted)}/${esc(r.attempts)} primeiras tentativas aprovadas${Number.isFinite(r.age_ms) && r.age_ms >= 0 ? ` · última há ${esc(Math.round(r.age_ms / 3600000))} h` : ""}</div>`).join("")}${j.adaptive_route.history_evaluated ? `<div class="hint">Histórico: ${esc(j.adaptive_route.history_scope || "—")} · métrica ${esc(j.adaptive_route.history_metric || "—")}</div>` : `<div class="hint">Histórico não usado nesta decisão</div>`}${routeRows(j.adaptive_route.excluded).map(r=>`<div class="hint">Excluído: ${esc(r.model)} (${esc(r.role)}) · ${esc(r.reason)}</div>`).join("")}<div class="hint">Custo: ${esc(j.adaptive_route.cost_policy || "—")}</div></div></div>` : "";
    const dependencies = Array.isArray(j.dependencies) ? j.dependencies : [];
    const schedule = j.schedule || {};
    const scheduleHtml = `<div class="sec"><h4>Agendamento</h4><div class="box">
      <div class="hint">Prioridade: ${schedule.manual_priority == null ? "Automática" : "P"+esc(schedule.manual_priority)}${schedule.retry_after > Date.now() ? " · Retoma após "+esc(new Date(schedule.retry_after).toLocaleString("pt-PT")) : ""}</div>
      ${schedule.retry_reason ? `<div class="hint">${esc(schedule.retry_reason)}</div>` : ""}
      ${dependencies.map(d=>`<div class="hint">Tarefa #${esc(d.prerequisite)} · ${d.st==="done" && d.pr_state==="merged" ? "Integrada" : "Pendente"} (${esc(d.st || "desconhecida")})</div>`).join("")}
      ${j.schedule_editable ? `<form id="jobSchedule" class="fm"><label>Prioridade</label><select name="priority">${[["","Automática"],["0","P0"],["1","P1"],["2","P2"],["3","P3"]].map(([v,label])=>`<option value="${v}" ${String(schedule.manual_priority ?? "")===v?"selected":""}>${label}</option>`).join("")}</select><label>IDs das tarefas pré-requisito</label><input name="dependencies" type="text" value="${esc(dependencies.map(d=>d.prerequisite).join(", "))}" placeholder="12, 34"><div class="hint">Cada pré-requisito deve estar concluído e a sua PR integrada.</div><div class="acts"><button type="submit">Guardar agendamento</button></div><div id="scheduleMsg" class="msg" aria-live="polite"></div></form>` : ""}
      </div></div>`;
    const retry = window.AO.retryStates?.get(id);
    const cs = j.cost && j.cost.n ? `<div class="msg">Cost: ${j.cost.usd != null ? usd(j.cost.usd) + " API" : ""}${j.cost.usd != null && j.cost.val != null ? " · " : ""}${j.cost.val != null ? usd(j.cost.val) + " login value" : ""}${j.cost.usd == null && j.cost.val == null ? "unknown" : ""} · ${Math.round((j.cost.ti || 0) / 1000)}k in, ${Math.round((j.cost.tou || 0) / 1000)}k out</div>` : "";
    const events = normalizeJobEvents(j.ev);
    const loadEvents = async () => {
      const next = await get("/api/job?id=" + id, { reloadOnUnauthorized: false });
      if (!next || next.error || dr.hidden || cur !== "job" || jid !== id) throw new Error("Registo indisponível");
      return next.ev;
    };
    const logs = jobLogPanel(events);
    if (j.st === "approve") {
      B.innerHTML = `<div class="sec"><div class="box"><div class="hd2"><b>${esc(j.repo)}${j.num ? " #" + j.num : j.ext ? " (reported by " + esc(j.ext) + ")" : " (found by Hunter)"}</b>${j.url ? `<a class="a" href="#" data-u="${esc(j.url)}">${j.num ? "open issue" : "open repository"}</a>` : ""}</div><div class="msg">Tipo: ${esc(work)} · Built and tested on ${esc(j.h || "")}. Nothing is on GitHub yet.</div>${cs}</div></div>
      <div class="sec"><h4>Pull request</h4><input type="text" id="pt" value="${esc(j.pt || j.title)}"><textarea id="pb" style="min-height:220px;margin-top:8px">${esc(j.pb || "")}</textarea></div>
      ${j.proof ? `<div class="sec"><h4>Proof</h4><pre class="df">${esc((j.proof.a || "") + "\n\n" + (j.proof.b || ""))}</pre></div>` : ""}
      <div class="sec"><h4>Diff</h4>${dview(j.df)}
      ${j.revision ? `<details><summary>Diff original, incluindo metadados</summary><pre class="df" id="approvalRaw"></pre></details>` : ""}</div>
      <div class="acts"><button class="pri" id="ba">Submit pull request</button><button class="dng" id="bd">Drop</button></div><div class="msg" id="jm"></div>
      ${logs}`;
      if (j.revision) $("approvalRaw").textContent = j.df;
      bindJobLogs(events, loadEvents);
      $("ba").onclick = async () => {
        busy($("ba"), true, "Submitting…");
        const button = $("ba");
        const r = await post({ a: "approve", id, revision: j.revision, pt: $("pt").value, pb: $("pb").value })
          .catch(() => ({ error: "Resultado por confirmar. Consulte o estado do trabalho antes de repetir." }));
        if (dr.hidden || cur !== "job" || jid !== id || $("ba") !== button) return;
        if (r.error) { busy($("ba"), false, "Submit pull request"); $("jm").className = "msg bad2"; $("jm").textContent = r.error; return; }
        A.apply(r); hide();
      };
      $("bd").onclick = async () => {
        if ($("bd").dataset.sure !== "1") { $("bd").dataset.sure = "1"; $("bd").textContent = "Click again to drop"; return; }
        A.apply(await post({ a: "drop", id })); hide();
      };
      return;
    }
    B.innerHTML = `<div class="sec"><div class="box"><div class="hd2"><b>${esc(j.title)}</b><span class="pill">${esc(j.st)}</span></div><div class="msg">${esc(j.repo)} ${esc(tag)} · ${esc(work)}${j.h ? " · " + esc(j.h) : ""}\n${esc(j.why || "")}</div>${cs}
      <div class="acts">${j.url ? `<button data-u="${esc(j.url)}">Open on GitHub</button>` : ""}${!["done", "drop"].includes(j.st) ? `<button class="dng" data-d="${id}">Drop</button>` : ""}${j.st === "drop" && j.kind === "fix" ? `<button data-rq="${id}" ${window.AO.retryStates?.get(id)?.pending ? "disabled" : ""}>Try again</button>` : ""}</div><div class="msg ${retry?.error ? "bad2" : ""}" data-requeue-message="${id}" aria-live="polite">${esc(retry?.error || "")}</div></div></div>
      ${scheduleHtml}
      ${adaptiveRoute}
      ${failure}
      ${j.df ? `<div class="sec"><h4>Diff</h4>${dview(j.df)}</div>` : ""}
      ${logs}`;
    bindJobLogs(events, loadEvents);
    const scheduling = $("jobSchedule");
    if (scheduling) scheduling.onsubmit = async (event) => {
      event.preventDefault();
      const v = fv(scheduling), msg = $("scheduleMsg");
      const ids = v.dependencies.trim() ? v.dependencies.split(",").map(x=>x.trim()) : [];
      if (ids.some(x=>!/^\d+$/.test(x) || !Number.isSafeInteger(Number(x)) || Number(x)<=0)) { msg.textContent="IDs inválidos."; return; }
      const button = scheduling.querySelector("button");
      button.disabled = true;
      try {
        const result = await post({a:"schedule",id,priority:v.priority===""?null:Number(v.priority),dependencies:ids.map(Number)});
        if (result.error) { msg.textContent=result.error; return; }
        A.apply(result); await job(id);
      } catch (error) { msg.textContent=String(error.message || error); }
      finally { button.disabled=false; }
    };
  };
  A.job = job;

  const setup = async () => {
    ck = ck || (await get("/api/check"));
    cfg = await get("/api/cfg");
    show("Set up ApolloOffice", "setup");
    const row = (k, l) => `<div class="ck" style="margin:4px 0"><b class="${ck[k].ok ? "ok2" : "bad2"}">${ck[k].ok ? "ok" : "missing"}</b> ${l}: ${esc(ck[k].m)}</div>`;
    const hs = cfg.hosts.length, rs = cfg.repos.length;
    B.innerHTML = `<div class="sec"><h4>1 · Tools</h4><div class="box">${row("git", "git")}${row("bash", "bash")}${row("gh", "GitHub CLI")}${row("claude", "Claude Code")}${row("codex", "Codex CLI")}${row("docker", "Docker")}<div class="acts"><button id="br">Check again</button></div></div></div>
      <div class="sec"><h4>2 · Where code is built</h4><div class="box"><div class="ck"><b class="${hs ? "ok2" : "bad2"}">${hs ? "ok" : "todo"}</b> ${hs ? hs + " machine(s)" : "Add this computer (Docker recommended)."}</div><div class="acts"><button id="bh">${hs ? "Machines" : "Add machine"}</button></div></div></div>
      <div class="sec"><h4>3 · Repositories</h4><div class="box"><div class="ck"><b class="${rs ? "ok2" : "bad2"}">${rs ? "ok" : "todo"}</b> ${rs ? rs + " repository(s)" : "Add a GitHub repository to work on."}</div><div class="acts"><button id="bp">${rs ? "Repos" : "Add repository"}</button></div></div></div>
      <div class="msg">Workers use your own Claude Code login and your own GitHub account. Pull requests wait for your approval unless you change that per repository.</div>`;
    $("br").onclick = async () => { ck = await get("/api/check"); setup(); };
    $("bh").onclick = hosts;
    $("bp").onclick = repos;
  };

  const steward = async () => {
    show("PR Steward · diagnóstico", "steward");
    B.innerHTML = '<div class="msg">A consultar a fila de revisão…</div>';
    let data;
    try { data = await get("/api/steward"); }
    catch (error) { B.innerHTML = `<div class="warn">Não foi possível consultar o Steward: ${esc(error.message || error)}</div>`; return; }
    const reports = data.repos || [];
    const shortSha = (sha) => typeof sha === "string" && sha ? sha.slice(0, 10) : "n/d";
    const stateLabels = {
      draft:"drafts", conflito:"conflitos", duplicado_possivel:"possíveis duplicações",
      sobreposicao:"sobreposições", ci_falhou:"CI falhou", ci_pendente:"CI pendente",
      revisao_pendente:"revisão pendente", revisao_final_necessaria:"revalidar gates"
    };
    const elapsed = (ms) => {
      const m = Math.max(0, Math.floor(Number(ms || 0) / 60000));
      return m < 60 ? `${m} min` : `${Math.floor(m / 60)} h ${m % 60} min`;
    };
    B.innerHTML = `<div class="sec"><div class="box">
      <b>PR Steward — análise automática</b>
      <div class="hint">Consulta o GitHub periodicamente. Identifica PRs duplicadas, conflitos, checks e revisões pendentes. As opções de integração são configuradas em Repos e ficam desligadas por omissão.</div>
      <div class="acts"><button id="steRefresh" type="button">Atualizar painel</button></div>
    </div></div>
    ${reports.map(({ repo, report, error, merge_error, repair_error, drops }) => {
      const rows = [...(report?.prs || [])].sort((a,b) => (Number(a.priority ?? 9) - Number(b.priority ?? 9)) || (Number(b.number) - Number(a.number)));
      const stateCounts = report?.summary?.states || {};
      const stateBreakdown = Object.entries(stateLabels)
        .filter(([key]) => Number(stateCounts[key] || 0) > 0)
        .map(([key, label]) => `${stateCounts[key]} ${label}`).join(" · ");
      const at = report?.at ? new Date(report.at).toLocaleString("pt-PT") : "sem leitura";
      const mode = !report?.merge_enabled ? "Apenas auditoria — integrações desativadas" : report?.local_merge_enabled ? "Integração local com provas obrigatórias" : "Integração com proteção GitHub obrigatória";
      const repairs = report?.repair_enabled ? "Encaminhamento de revisões ativo" : "Encaminhamento de revisões desativado";
      return `<div class="sec"><h4>${esc(repo)}</h4><div class="box">
        <div class="msg">${esc(String(report?.summary?.total ?? rows.length))} PRs abertas · ${esc(at)} · ${esc(mode)} · ${esc(repairs)} · Revalidações pendentes: ${esc(String(report?.queue?.pending_rechecks ?? 0))} · mais antiga: ${esc(elapsed(report?.queue?.oldest_age_ms))}${error?.error ? " · Último erro: " + esc(error.error) : ""}</div>
        ${stateBreakdown ? `<div class="hint">Por estado: ${esc(stateBreakdown)}</div>` : ""}
        ${repair_error?.error ? `<div class="warn">Revisão não encaminhada: ${esc(repair_error.error)}</div>` : ""}
        ${merge_error?.reason ? `<div class="warn">Integração bloqueada: ${esc(merge_error.reason)}</div>` : ""}
        <div class="hint">Falhas registadas: ${esc(String(drops?.total ?? 0))} · recuperação automática: ${drops?.enabled ? "ativa" : "desativada"} · recuperáveis: ${esc(String((drops?.jobs || []).filter(j => j.safe_auto).length))}</div>
        ${!report || report.error ? '<div class="warn">Sem diagnóstico completo. Não é possível concluir que alguma PR esteja pronta.</div>' : ""}
        ${rows.length ? rows.map((p) => `<div class="ck" style="margin:5px 0;align-items:flex-start;gap:8px">
          <span class="pill">${esc(String(p.number))}</span><div style="flex:1;min-width:0">
            <a href="${esc(p.url || "#")}" target="_blank" rel="noopener noreferrer"><b>${esc(p.title || "PR")}</b></a>
            <div class="hint">Prioridade P${esc(String(p.priority ?? 9))} · Estado: ${esc(p.state)} · CI: ${esc(p.checks)} · Revisão: ${esc(p.review || "não verificada")}</div>
            <div class="hint">HEAD ${esc(shortSha(p.head_sha))} · base ${esc(p.base || "?")} @ ${esc(shortSha(p.base_sha))} · atualizada: ${esc(p.updated_at ? new Date(p.updated_at).toLocaleString("pt-PT") : "n/d")}</div>
            <div class="hint">Próximo passo: ${esc(p.next_action || "Rever PR")}</div>
            ${p.recheck ? `<div class="hint">Revalidação #${esc(String(p.recheck.id))}: ${esc(p.recheck.state)} · ${esc(elapsed(p.recheck.age_ms))} · HEAD/base: ${p.recheck.matches_head && p.recheck.matches_base ? "atuais" : "desatualizados"}${p.recheck.why ? " · " + esc(p.recheck.why) : ""}</div>` : ""}
            ${p.branch_update ? `<div class="${p.branch_update.status === "error" || p.branch_update.status === "blocked" ? "warn" : "hint"}">Atualização da branch: ${esc(p.branch_update.message || p.branch_update.error || p.branch_update.status)} · ${esc(p.branch_update.status)}</div>` : ""}
            ${p.overlaps?.length ? `<div class="hint bad2">Ficheiros em comum com: #${p.overlaps.map(Number).join(", #")}</div>` : ""}
            ${p.possible_duplicates?.length ? `<div class="hint bad2">Possível duplicação da issue: #${p.possible_duplicates.map(Number).join(", #")}</div>` : ""}
          </div></div>`).join("") : '<div class="empty">Não foram identificadas PRs nesta leitura.</div>'}
      </div></div>`;
    }).join("") || '<div class="empty">Não existem repositórios ativos.</div>'}`;
    B.querySelector("#steRefresh").onclick = steward;
  };
  A.steward = steward;

  // F15.2: queue explanation, opened from the existing queue chip (no new
  // layout). Real data or explicit "desconhecido", never invented values.
  const queueReasons = {draining:"escritório em drenagem",retry_cooldown:"em espera",dependencies_pending:"aguarda dependências",
    paused:"em pausa",budget:"orçamento",assigned:"já atribuída",hunter_paused:"Hunter em pausa",hunt_blocked:"caça bloqueada",hunter_quota:"quota do Hunter",
    repository_disabled:"repositório inativo",repository_without_ci:"repositório sem CI",repository_unknown:"repositório desconhecido",repository_quota:"quota do repositório"};
  const queueDur = (ms) => Number.isFinite(ms) && ms >= 0 ? (ms < 60000 ? Math.round(ms / 1000) + " s" : ms < 3600000 ? Math.round(ms / 60000) + " min" : (ms / 3600000).toFixed(1) + " h") : "desconhecido";
  const queueClock = (t) => Number.isFinite(t) ? new Date(t).toLocaleTimeString("pt-PT") : "?";
  const queueHtml = (v) => {
    if (!v || !Array.isArray(v.jobs)) return `<div class="box">Fila indisponível · estado desconhecido</div>`;
    const why = (b) => (Array.isArray(b) ? b : []).filter((x) => x && typeof x === "object").map((x) => {
      let t = queueReasons[x.reason] || String(x.reason || "motivo desconhecido");
      if (x.reason === "retry_cooldown") t += " até " + queueClock(x.until) + (x.detail ? " · " + x.detail : "");
      if (x.reason === "dependencies_pending" && Array.isArray(x.jobs)) t += " #" + x.jobs.join(", #");
      if (x.reason === "budget" && x.detail) t += " · " + x.detail;
      if (x.reason === "paused" && Array.isArray(x.lanes)) t += " (" + x.lanes.join(", ") + ")";
      return esc(t);
    }).join("; ");
    const providers = (Array.isArray(v.providers) ? v.providers : []).filter((p) => p && p.state && p.state !== "ready");
    const head = `<div class="box"><b>Próxima tarefa elegível:</b> ${v.next == null ? (v.draining ? "nenhuma (drenagem)" : Array.isArray(v.paused) && v.paused.length ? "nenhuma (em pausa)" : "nenhuma") : "#" + esc(v.next)} · ${esc(v.total)} na fila${Number.isFinite(v.eligible_total) ? " · " + v.eligible_total + " elegíveis" : ""}${v.jobs.length < v.total ? " (listadas as primeiras " + v.jobs.length + "; elegibilidade avaliada em todas)" : ""}${v.reconciling_hunter_results > 0 ? " · " + esc(v.reconciling_hunter_results) + " resultado(s) do Hunter em reconciliação" : ""}
      <div class="hint">Ordem do scheduler real. Capacidade do worker, estado de CI remoto e exclusões por máquina são verificados só na admissão.</div>
      <div class="hint">Fornecedores: ${providers.length ? providers.map((p) => esc((p.id || "?") + " " + (p.state || "") + (p.until ? " até " + queueClock(p.until) : ""))).join(", ") : "sem cooldown registado"}</div></div>`;
    const rows = v.jobs.map((j) => `<div class="box" data-qj="${esc(j.id)}"><b>#${esc(j.id)}</b> ${esc(j.repo)} · ${esc(j.kind)} · ${esc(j.st)} · prioridade ${esc(j.manual_priority ?? j.priority)}
      <div>${j.eligible ? (j.id === v.next ? "<b>próxima</b>" : "elegível") : "bloqueada: " + why(j.blocked)}</div>
      <div class="hint">${esc(j.title || "")}</div>
      <div class="hint">Idade ${queueDur(j.age_ms)} · tentativas ${esc(j.attempts ?? 0)}${j.last_outcome ? " · última " + esc(j.last_outcome) : ""} </div>
      <div class="hint">Tempo por fase: ${["repro", "fixer", "review", "ci", "submit"].map((k) => k + " " + queueDur(j.phase_ms && typeof j.phase_ms === "object" ? j.phase_ms[k] : (k === "fixer" ? j.fixer_ms : null))).join(" · ")}</div></div>`).join("");
    return head + (rows || `<div class="box">Fila vazia</div>`);
  };
  const queue = async () => {
    show("Fila", "queue");
    B.innerHTML = queueHtml(await get("/api/queue").catch(() => null));
  };
  A.queue = queue;
  if ($("cQ")) {
    $("cQ").setAttribute("role", "button");
    $("cQ").tabIndex = 0;
    $("cQ").title = "Ver a fila e a próxima tarefa";
    $("cQ").onclick = queue;
    $("cQ").onkeydown = (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); queue(); } };
  }

  $("bRepos").onclick = repos;
  $("bSteward").onclick = steward;
  $("bCost").onclick = costs;
  $("bHosts").onclick = hosts;
  A.hosts = hosts;
  $("bSet").innerHTML = A.GEAR;
  $("bSet").onclick = settings;
  document.addEventListener("keydown", (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key === "s" && !dr.hidden && cur === "set" && $("sbar") && !$("sbar").hidden) { e.preventDefault(); $("fs").requestSubmit(); }
  });
  let asked = false;
  A.onState = (s) => {
    if (!asked && (s.nr === 0 || !s.hs.length)) { asked = true; setup(); }
    if (cur === "job" && jid && !dr.hidden) {
      const q = s.q.find((x) => x.id === jid);
      if (!q && T.textContent.startsWith("Review")) hide();
    }
  };
})();
