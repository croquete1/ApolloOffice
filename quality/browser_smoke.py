#!/usr/bin/env python3
"""Render the pixel-themed operational dashboard with synthetic local state."""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

UI_DIR = Path(__file__).resolve().parent.parent / "ui"
ROLES = ("scout", "guard", "vet", "watcher", "hunter", "repro", "fixer", "ci", "reviewer", "submit")


def fixture(active: bool, telemetry: str = "", codex: dict | None = None) -> dict:
    """Build an API-shaped snapshot with a staged Fixer job when requested."""
    stamp = int(time.time() * 1000)
    if telemetry == "skew":
        # Simula um servidor dez minutos atrás do relógio do navegador.
        stamp -= 600_000
    workers = {
        role: {"st": "idle", "say": "", "job": None, "md": "", "hold": False,
               "t": stamp, "mood": "", "cmds": [], "tk": 0}
        for role in ROLES
    }
    jobs, counts, events, prs = [], {}, [], []
    steward_prs = []
    if active:
        workers["fixer"].update({
            "st": "work", "say": "GREEN: implementing the fix for #123",
            "job": 17, "md": "ollama:qwen3:8b", "tk": 1240,
        })
        jobs = [{
            "id": 17, "repo": "example/apollo", "num": 123,
            "kind": "fix", "title": "Validar dashboard",
            "url": "https://github.com/example/apollo/issues/123",
            "st": "fix", "why": "", "pr": None, "t0": stamp, "t1": 0,
            "red_stage": "committed", "red_commit": "synthetic-red-commit",
            "green_commit": None,
        }]
        prs = [{
            "repo": "example/apollo", "num": 44, "st": "open",
            "title": "Fix dashboard issue", "url": "https://github.com/example/apollo/pull/44",
            "upd": stamp, "merged": None,
        }]
        # The queue preview omits the second project and most review jobs.
        counts = {"ready": 2, "fix": 1, "review": 4, "done": 6, "drop": 3}
        events = [{"t": stamp, "w": "fixer", "m": "GREEN: implementing the fix for #123", "j": 17}]
        steward_prs = [{
            "repo": "example/apollo", "num": number, "title": f"Steward PR {number}",
            "url": f"https://github.com/example/apollo/pull/{number}",
            "state": "ci_pendente", "priority": number, "next_action": "Aguardar testes",
        } for number in range(1, 41)]
    # Idle workers still belong to a configured office. Zero projects opens setup.
    projects = [{"repo": name, "on_": 1} for name in ("example/apollo", "example/other")]
    return {
        "t": stamp, "v": "smoke-fixture", "nr": len(projects), "rp": projects,
        "byRepo": [
            {"repo": "example/apollo", "st": "done", "n": 6},
            {"repo": "example/apollo", "st": "fix", "n": 1},
            {"repo": "example/apollo", "st": "review", "n": 2},
            {"repo": "example/other", "st": "drop", "n": 3},
            {"repo": "example/other", "st": "ready", "n": 2},
            {"repo": "example/other", "st": "review", "n": 2},
        ] if active else [],
        "o": {"off": False, "man": False, "pause": "", "warn": False,
              "net": {"local": True, "gh": True, "an": True}},
        "w": workers, "q": jobs, "dn": [], "pr": prs, "mg": [], "ev": events,
        "n": counts, "done24": 3 if active else 0,
        "pr_steward": {
            "total": 112 if active else 0,
            "blocked": 108 if active else 0,
            "repos": [{"repo": "example/apollo", "total": 112, "blocked": 108}] if active else [],
            "prs": steward_prs,
        },
        "delivery": {"merged_fixes": 1 if active else 0},
        "prod24": [{"g": 2, "n": 1}, {"g": 0, "n": 2}] if active else [],
        "fl": [], "ln": {}, "cil": {},
        "hs": [{"id": "local", "on_": 1, "dk": 1, "ln": 2}],
        "hst": {"local": {"t": stamp, "cpu": 8, "load": 0.7, "mem": [16384, 8192], "disk": [96, 33]}},
        "tdd": {
            "active": True, "repos": ["example/apollo"],
            "primary": "ollama:qwen3:8b", "fallback": "codex:gpt-6-luna",
            "fallback_effort": "max", "reviewer": "cc:opus",
        },
        "lm": None, "star": None,
        # Valores sintéticos exclusivos dos testes, não dados da conta.
        "codex_usage": codex,
    }


class Handler(SimpleHTTPRequestHandler):
    """Serve actual UI files and a controlled API snapshot."""
    state: dict = {}
    quota_mode = "normal"
    expected_mobile = False

    def __init__(self, *args, **kwargs):
        super().__init__(*args, directory=str(UI_DIR), **kwargs)

    def do_GET(self):
        if urlsplit(self.path).path in ("/", "/index.html"):
            html = (UI_DIR / "index.html").read_text(encoding="utf-8")
            probe = r"""
<script>
(function () {
  if (window.top !== window) return; // the 390 px iframe only renders
  // Sample the live raster, not merely the existence of a canvas element.
  function canvasPainted(canvas) {
    if (!canvas || !canvas.width || !canvas.height) return false;
    var pixels = canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height).data;
    var colors = new Set();
    for (var i = 0; i < pixels.length; i += 4 * 31) {
      if (pixels[i + 3]) colors.add(pixels[i] + "," + pixels[i + 1] + "," + pixels[i + 2]);
      if (colors.size >= 2) return true;
    }
    return false;
  }
  // Controllable clock: the probe can advance performance.now() to prove
  // that, with motion off, elapsed time no longer moves the scene.
  var realNow = performance.now.bind(performance), clockOffset = 0;
  performance.now = function () { return realNow() + clockOffset; };
  // Count redraws of the visible canvas (one drawImage per rendered frame).
  window.__aoDraws = 0;
  var drawImage = CanvasRenderingContext2D.prototype.drawImage;
  CanvasRenderingContext2D.prototype.drawImage = function () {
    if (this.canvas && this.canvas.id === "cv") window.__aoDraws++;
    return drawImage.apply(this, arguments);
  };
  // Fingerprint of the live raster, to tell a moving scene from a still one.
  function rasterHash(canvas) {
    var pixels = canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height).data;
    var h = 0;
    for (var i = 0; i < pixels.length; i += 4 * 7) {
      h = (h * 31 + pixels[i] * 3 + pixels[i + 1] * 5 + pixels[i + 2]) >>> 0;
    }
    return h;
  }
  // Headless --dump-dom keeps the window at least 500 px wide; real phones
  // are 390 px. Responsive checks run in a 390x844 iframe of the same page.
  function responsiveErrors(doc) {
    var found = [];
    // Rendered text extent (text may overflow its element's box).
    function textRect(el) {
      var range = el.ownerDocument.createRange();
      range.selectNodeContents(el);
      return range.getBoundingClientRect();
    }
    function overlaps(a, b) {
      var r = textRect(a), q = textRect(b);
      return r.width && q.width && r.left < q.right - 1 && q.left < r.right - 1 &&
             r.top < q.bottom - 1 && q.top < r.bottom - 1;
    }
    doc.querySelectorAll(".ao-metric").forEach(function (card) {
      var sub = card.querySelector(".ao-metric-sub");
      if (!sub) return;
      card.querySelectorAll("span:first-of-type small, span:first-of-type strong").forEach(function (t) {
        if (overlaps(sub, t)) found.push("Texto sobreposto no indicador: \"" + sub.textContent.trim() +
                                         "\" sobre \"" + t.textContent.trim() + "\"");
      });
      if (sub.scrollWidth > sub.clientWidth + 1) found.push("Texto truncado no indicador: " + sub.textContent.trim());
    });
    doc.querySelectorAll(".ao-pixel-tools button, .ao-pixel-tools select").forEach(function (el) {
      if (el.scrollWidth > el.clientWidth + 1 || el.getBoundingClientRect().right > doc.documentElement.clientWidth + 1)
        found.push("Controlo truncado na barra de projeto: " + (el.textContent || el.value).trim().slice(0, 30) +
                   " (" + el.scrollWidth + ">" + el.clientWidth + ")");
    });
    if (doc.documentElement.scrollWidth > doc.documentElement.clientWidth + 1)
      found.push("Overflow horizontal a 390 px");
    return found;
  }
  function phoneCheck(done) {
    if (!window.__AO_SMOKE_MOBILE__) { done([]); return; }
    var frame = document.createElement("iframe");
    frame.style.cssText = "position:absolute;left:0;top:0;width:390px;height:844px;border:0;visibility:hidden";
    frame.src = location.pathname + location.search;
    var started = Date.now();
    frame.onload = function () {
      (function wait() {
        var doc = frame.contentDocument, m = doc && doc.getElementById("aoMetricWorkers");
        var ready = m && m.textContent.includes(window.__AO_SMOKE_ACTIVE__ ? "1 / 10" : "0 / 10");
        if (ready || Date.now() - started > 4000) {
          var w = frame.contentWindow.innerWidth;
          var found = !ready ? ["O dashboard do iframe móvel não carregou os dados"] :
                      w === 390 ? responsiveErrors(doc) : ["Viewport móvel de teste com " + w + " px"];
          frame.remove();
          done(found);
        } else setTimeout(wait, 50);
      })();
    };
    document.body.appendChild(frame);
  }
  function closeList(assert, opener) {
    document.activeElement.dispatchEvent(new KeyboardEvent("keydown", {
      key: "Escape", bubbles: true, cancelable: true
    }));
    assert(document.getElementById("aoListOverlay").hidden && document.activeElement === opener,
           "O foco não regressou à lista");
  }
  function verifyRecentLists(assert, original) {
    const dialogCount = () => document.getElementById("aoListDialogCount").textContent;
    const dialogRows = selector => document.querySelectorAll("#aoListDialogContent " + selector);
    const closed = {...original.pr[0], num: 45, st: "closed", title: "PR fechada",
                    url: "https://github.com/example/apollo/pull/45"};
    const recent = {...original, pr: [closed, ...original.pr],
                    ev: Array.from({length: 10}, (_, i) => ({...original.ev[0], m: "Evento " + i}))};
    window.AO.apply(recent);
    const pulls = document.querySelector('[data-open-list="prs"]');
    pulls.focus();
    pulls.click();
    const closedRow = () => document.querySelector('#aoListDialogContent [data-pr-url$="/45"]');
    assert(dialogRows(".ao-pr-row").length === 2 && dialogCount() === "2" &&
           document.getElementById("aoPRSummary").textContent === "1",
           "O diálogo de PRs contou apenas as abertas");
    if (closedRow()) {
      closedRow().focus();
      window.AO.apply({...recent, pr: [{...closed, title: "Título novo"}]});
      assert(dialogCount() === "1" && dialogRows(".ao-pr-row").length === 1 &&
             closedRow()?.textContent.includes("Título novo") && document.activeElement === closedRow(),
             "A atualização da PR perdeu o conteúdo ou o foco");
      window.AO.apply(original);
      assert(!closedRow() && document.activeElement === document.getElementById("aoListClose"),
             "A PR removida continuou acessível no diálogo");
    }
    closeList(assert, pulls);
    window.AO.apply(recent);
    const historyButton = document.querySelector('[data-open-list="activity"]');
    historyButton.focus();
    historyButton.click();
    assert(dialogCount() === "10" && dialogRows(".ao-event").length === 10 &&
           document.getElementById("aoActivitySummary").textContent === "8",
           "O histórico contou apenas os eventos da pré-visualização");
    window.AO.apply({...recent, ev: [...recent.ev.slice(0, 9), {...recent.ev[9], m: "Evento alterado"}]});
    assert(dialogRows(".ao-event")[9]?.textContent.includes("Evento alterado"),
           "O histórico manteve o evento antigo fora da pré-visualização");
    window.AO.apply(original);
    assert(dialogCount() === "1" && dialogRows(".ao-event").length === 1,
           "O histórico não acompanhou a redução de eventos");
    closeList(assert, historyButton);
  }
  function verifyStagedDialog(assert, original, bell) {
    bell.focus();
    bell.click();
    const stagedCopy = () => document.querySelector('#aoListDialogContent [aria-label="Estado do pipeline test-first"]');
    assert(stagedCopy() && !stagedCopy().hasAttribute("aria-labelledby") && !stagedCopy().querySelector("[id]"),
           "O pipeline na lista depende de identificadores do painel");
    window.AO.apply({...original, tdd: {...original.tdd, active: false}});
    assert(!stagedCopy(), "O diálogo manteve o pipeline desativado");
    window.AO.apply(original);
    assert(stagedCopy(), "O diálogo não recuperou o pipeline");
    closeList(assert, bell);
  }
  function verify(motion, phone) {
    var errors = (phone || []).slice();
    function assert(value, message) { if (!value) errors.push(message); }
    try {
      // F15.1: active movements. With motion on the scene animates; the
      // motion toggle stops the per-frame redraw.
      assert(motion && motion.moving[0] !== motion.moving[1],
             "O canvas não animou com o movimento ligado " + JSON.stringify(motion));
      // With motion off, advancing the clock 10 s between two slow redraws
      // leaves the scene identical (handoff flights and moods, which follow
      // real time by design, have expired by then).
      assert(motion && motion.still && motion.still.length >= 2 &&
             motion.still.some(function (p) { return p[0] === p[1]; }),
             "O canvas continuou a animar com o movimento desligado " + JSON.stringify(motion));
      var modes = {};
      document.querySelectorAll(".ao-station[data-role]").forEach(function (el) {
        modes[el.dataset.role] = el.dataset.mode;
      });
      if (window.__AO_SMOKE_ACTIVE__) {
        assert(modes.fixer === "work", "O posto do Fixer não está em trabalho (" + modes.fixer + ")");
        assert(Object.keys(modes).every(function (r) { return r === "fixer" || modes[r] !== "work"; }),
               "Um agente parado aparece em trabalho");
      } else {
        assert(Object.keys(modes).length === 10 &&
               Object.keys(modes).every(function (r) { return modes[r] !== "work"; }),
               "Em repouso, um posto aparece em trabalho");
      }
      var app = document.getElementById("aoControlRoom");
      var canvas = document.getElementById("cv");
      var office = document.querySelector(".ao-office");
      var filter = document.getElementById("aoTaskFilter");
      var repoFilter = document.getElementById("aoRepoFilter");
      assert(Boolean(app), "O dashboard operacional não carregou");
      assert(canvas && office && canvas.parentElement === office, "O canvas pixelizado não está no escritório");
      assert(canvasPainted(canvas), "O canvas não apresentou uma imagem renderizada");
      var mobile = window.matchMedia("(max-width: 600px)").matches;
      assert(mobile === window.__AO_SMOKE_MOBILE__,
             "Viewport diferente do solicitado: " + window.innerWidth + "px");
      if (canvas && office && window.__AO_SMOKE_MOBILE__) {
        var canvasRect = canvas.getBoundingClientRect();
        var officeRect = office.getBoundingClientRect();
        assert(getComputedStyle(document.querySelector(".ao-metrics")).gridTemplateColumns.split(" ").length === 2,
               "Os indicadores não se reorganizaram em duas colunas móveis");
        assert(canvasRect.width > 300 && canvasRect.width <= officeRect.width + 1 &&
               officeRect.width <= window.innerWidth + 1 &&
               canvasRect.left >= officeRect.left - 1 && canvasRect.right <= officeRect.right + 1 &&
               canvasRect.left >= -1 && canvasRect.right <= window.innerWidth + 1,
               "O canvas pixelizado não cabe no escritório móvel (canvas=" + canvasRect.width + " @" + canvasRect.left +
                 ".." + canvasRect.right + ", escritório=" + officeRect.width + " @" + officeRect.left + ".." + officeRect.right + ")");
      }
      assert(canvas && ["pixelated", "crisp-edges"].includes(getComputedStyle(canvas).imageRendering),
             "O canvas não usa renderização pixelizada");
      assert(office && !getComputedStyle(office).backgroundImage.includes("office-panorama"),
             "A imagem panorâmica voltou a aparecer");
      assert(document.querySelectorAll(".ao-station[data-role]").length === 10,
             "O estado não tem os dez postos de agentes");
      assert(document.querySelectorAll("#aoAgentList .ao-agent-row").length === 10,
             "A lista de estado dos dez agentes não carregou");
      assert(Boolean(filter && repoFilter), "Faltam os filtros de tarefa ou projeto");
      assert(Boolean(document.getElementById("aoPipeline")), "O módulo do fluxo de trabalho não carregou");
      assert(Array.from(document.querySelectorAll("#aoControlRoom img[src]")).every(
        image => image.complete && image.naturalWidth > 0),
        "A vista moderna pediu uma imagem indisponível");
      assert(Boolean(document.getElementById("aoTasksList") && document.getElementById("aoPRList") &&
                     document.getElementById("aoEventList")), "Falta o módulo de tarefas, PRs ou atividade");
      assert(Boolean(document.getElementById("aoProductivityChart") && document.getElementById("aoMachines")),
             "Falta o módulo de produtividade ou recursos");
      assert(!document.querySelector('link[href="premium.css"]') &&
             !document.querySelector('script[src="office-motion.js"]'),
             "Uma folha ou animação do redesign anterior continua ativa");
      if (window.__AO_SMOKE_MOBILE__) {
        assert(document.documentElement.scrollWidth <= window.innerWidth,
               "O dashboard móvel tem overflow horizontal");
      }
      // The legacy station grid is intentionally hidden in the pixel dashboard.
      // Exercise visible agent buttons, not hidden legacy controls.
      var agentRows = Array.from(document.querySelectorAll("#aoAgentList .ao-agent-row"));
      assert(agentRows.every(row => row.getClientRects().length > 0 && row.tabIndex >= 0),
             "Os controlos visíveis dos agentes não estão acessíveis");
      var fixer = document.querySelector('#aoAgentList .ao-agent-row[data-role="fixer"]');
      assert(fixer && fixer.getClientRects().length > 0, "O controlo visível do Fixer não existe");
      if (window.__AO_SMOKE_ACTIVE__) {
        assert(document.getElementById("aoMetricWorkers").textContent.includes("1 / 10"),
               "A contagem de agentes ativos não reflete o Fixer");
        assert(document.getElementById("aoMetricDone").textContent.trim() === "1",
               "O total de correções integradas não reflete o relatório do steward");
        assert(document.getElementById("aoTasksList").textContent.includes("Validar dashboard"),
               "A tarefa real não aparece no módulo de tarefas");
        assert(document.getElementById("aoPRList").textContent.includes("Fix dashboard issue"),
               "O PR real não aparece no módulo de pull requests");
        assert(document.getElementById("aoEventList").textContent.includes("implementing the fix for #123"),
               "O evento real não aparece no módulo de atividade");
        assert(document.getElementById("aoStewardSummary").textContent.includes("112 abertas · 108 por tratar"),
               "A fila do Steward mostra apenas a amostra de PRs em vez do total do relatório");
        assert(document.getElementById("aoRepoFilter").value === "" &&
               Array.from(repoFilter.options).some(option => option.value === "example/apollo"),
               "O filtro não contém o repositório ativo");
        assert(document.querySelectorAll("#aoProductivityChart .ao-merge-graph span").length === 24,
               "A produtividade não mostra as 24 horas");
        assert(document.getElementById("aoMachines").textContent.includes("local"),
               "Os recursos da máquina local não aparecem");
        var staged = document.getElementById("aoStagedPanel");
        var models = document.getElementById("aoStagedModels");
        assert(staged && !staged.hidden, "O módulo TDD test-first não está visível");
        assert(models && models.textContent.includes("Qwen3 8B") &&
               models.textContent.includes("GPT-6 Luna") && models.textContent.includes("Claude Opus"),
               "Os modelos staged não refletem a configuração do controlador");
        assert(document.getElementById("aoStagedStatus").textContent.includes("GREEN em execução"),
               "O estado GREEN não acompanha o trabalho ativo");
        const checkTotals = (total, pipeline, office) => {
          const values = selector => Array.from(document.querySelectorAll(selector),
                                                 node => node.textContent.trim()).join(",");
          assert(document.getElementById("aoMetricQueue").textContent.trim() === total &&
                 document.getElementById("aoNavTasks").textContent.trim() === total,
                 "O total de tarefas diverge do âmbito selecionado");
          const caption = document.getElementById("aoMetricQueue").parentElement.querySelector("small");
          assert(caption.textContent.endsWith(repoFilter.value ? "no projeto" : "no sistema"),
                 "O título do total de tarefas indica o âmbito errado");
          assert(values("#aoPipeline .ao-pipeline-value") === pipeline &&
                 values("#aoOfficeCheck .ao-check-count") === office,
                 "As contagens por fase divergem do âmbito selecionado");
        };
        checkTotals("7", "2,0,0,0,1,0,4,0,0,0", "3,0,4,0");
        filter.value = "validar dashboard";
        filter.dispatchEvent(new Event("input", {bubbles: true}));
        assert(document.querySelectorAll("#aoTasksList .ao-data-row").length === 1,
               "A pesquisa não encontrou a tarefa correspondente");
        filter.value = "no-matching-task";
        filter.dispatchEvent(new Event("input", {bubbles: true}));
        assert(document.querySelector("#aoTasksList .ao-empty"), "A pesquisa não mostrou o estado sem resultados");
        checkTotals("7", "2,0,0,0,1,0,4,0,0,0", "3,0,4,0");
        filter.value = "";
        filter.dispatchEvent(new Event("input", {bubbles: true}));
        repoFilter.value = "example/apollo";
        repoFilter.dispatchEvent(new Event("change", {bubbles: true}));
        assert(document.getElementById("aoTasksList").textContent.includes("Validar dashboard"),
               "O filtro por projeto removeu indevidamente o projeto selecionado");
        checkTotals("3", "0,0,0,0,1,0,2,0,0,0", "1,0,2,0");
        repoFilter.value = "example/other";
        repoFilter.dispatchEvent(new Event("change", {bubbles: true}));
        checkTotals("4", "2,0,0,0,0,0,2,0,0,0", "2,0,2,0");
        assert(!document.getElementById("aoTasksList").textContent.includes("Validar dashboard"),
               "A lista mostra uma tarefa de outro projeto");
        repoFilter.value = "";
        repoFilter.dispatchEvent(new Event("change", {bubbles: true}));
        checkTotals("7", "2,0,0,0,1,0,4,0,0,0", "3,0,4,0");
        // The server returns at most 60 jobs. Decisions can fall outside that page.
        const original = window.AO.S;
        const fullPage = {
          ...original,
          q: Array.from({length: 60}, (_, i) => ({...original.q[0], id: 17 + i})),
          n: {fix: 60, approve: 1},
          byRepo: [{repo: "example/apollo", st: "fix", n: 60},
                   {repo: "example/other", st: "approve", n: 1}]
        };
        const bell = document.getElementById("aoBell");
        const checkDecisions = (count, label) => {
          assert(bell.querySelector(".ao-bell-dot").hidden === (count === 0) &&
                 bell.getAttribute("aria-label").includes(label),
                 "Aviso de decisões incorreto para " + (repoFilter.value || "todos") + " (" + count + ")");
        };
        window.AO.apply(fullPage);
        checkDecisions(1, "1 decisão pendente");
        repoFilter.value = "example/apollo";
        repoFilter.dispatchEvent(new Event("change", {bubbles: true}));
        checkDecisions(0, "Sem decisões pendentes");
        document.querySelector('#aoRepos [data-repo="example/other"]').click();
        checkDecisions(1, "1 decisão pendente");
        checkTotals("1", "0,0,0,0,0,0,0,0,1,0", "0,0,0,1");
        bell.focus();
        bell.click();
        const taskOverlay = document.getElementById("aoListOverlay");
        assert(staged.hidden && !document.querySelector("#aoListDialogContent .ao-staged-phases"),
               "O diálogo apresentou o pipeline de outro projeto");
        assert(!taskOverlay.hidden && document.getElementById("aoListDialogCount").textContent === "0 de 1" &&
               document.getElementById("aoListDialogContent").textContent.includes("lista recebida"),
               "O aviso não distinguiu as decisões fora da lista recebida");
        window.AO.apply({...fullPage, n: {fix: 60, approve: 2},
                         byRepo: [fullPage.byRepo[0], {...fullPage.byRepo[1], n: 2}]});
        checkDecisions(2, "2 decisões pendentes");
        assert(document.getElementById("aoListDialogCount").textContent === "0 de 2",
               "Uma alteração fora da lista não atualizou o diálogo aberto");
        const approval = {...original.q[0], repo: "example/other", id: 99, st: "approve"};
        const visible = {...fullPage, q: [...fullPage.q.slice(0, 59), approval],
                         n: {fix: 59, approve: 1}, byRepo: [{...fullPage.byRepo[0], n: 59}, fullPage.byRepo[1]]};
        window.AO.apply(visible);
        const decision = () => document.querySelector('#aoListDialogContent [data-job="99"]');
        assert(decision() && document.getElementById("aoListDialogCount").textContent === "1",
               "Uma decisão recebida não apareceu no diálogo aberto");
        if (decision()) {
          decision().focus();
          window.AO.apply({...visible, q: [...visible.q.slice(0, 59), {...approval, title: "Decisão atualizada"}]});
          assert(document.activeElement === decision() && decision().textContent.includes("Decisão atualizada"),
                 "A atualização perdeu o foco da decisão");
          window.AO.apply(fullPage);
          assert(!decision() && document.activeElement === document.getElementById("aoListClose"),
                 "A decisão removida deixou um controlo ativo ou perdeu o foco");
        }
        closeList(assert, bell);
        repoFilter.value = "";
        repoFilter.dispatchEvent(new Event("change", {bubbles: true}));
        window.AO.apply(original);
        checkDecisions(0, "Sem decisões pendentes");
        verifyRecentLists(assert, original);
        verifyStagedDialog(assert, original, bell);
        var reviewer = document.querySelector('#aoAgentList .ao-agent-row[data-role="reviewer"]');
        assert(reviewer && reviewer.getClientRects().length > 0,
               "O controlo visível do Reviewer não existe");
        fixer.focus();
        fixer.click();
        var overlay = document.getElementById("aoAgentOverlay");
        assert(overlay && !overlay.hidden, "O detalhe do agente não abriu");
        var detailTitle = document.getElementById("aoDetailTitle");
        assert(detailTitle && detailTitle.textContent.trim().toLowerCase() === "fixer",
               "O primeiro detalhe não mostra o Fixer");
        assert(document.activeElement === overlay.querySelector(".ao-agent-dialog"),
               "O detalhe não recebeu foco");
        document.activeElement.dispatchEvent(new KeyboardEvent("keydown", {
          key: "Escape", bubbles: true, cancelable: true
        }));
        assert(overlay.hidden, "O detalhe do agente não fechou com Escape");
        assert(document.activeElement === fixer, "O foco não regressou ao agente");
        fixer.click();
        document.getElementById("aoDetailClose").click();
        assert(overlay.hidden && document.activeElement === fixer,
               "O botão de fechar não restaurou o foco");
        if (reviewer && overlay) {
          reviewer.focus();
          reviewer.click();
          var dialog = overlay.querySelector(".ao-agent-dialog");
          assert(!overlay.hidden && detailTitle && detailTitle.textContent.trim().toLowerCase() === "reviewer",
                 "Ao mudar de agente, o detalhe não trocou do Fixer para o Reviewer");
          assert(dialog && document.activeElement === dialog, "O diálogo do Reviewer não recebeu foco");
          if (dialog) {
            dialog.dispatchEvent(new KeyboardEvent("keydown", {
              key: "Escape", bubbles: true, cancelable: true
            }));
          }
          assert(overlay.hidden && document.activeElement === reviewer,
                 "Escape não fechou o detalhe e devolveu o foco ao Reviewer");
          reviewer.focus();
          reviewer.click();
          assert(!overlay.hidden && document.activeElement === dialog,
                 "O detalhe do Reviewer não reabriu com foco no diálogo");
          if (dialog) {
            dialog.dispatchEvent(new MouseEvent("click", {bubbles: true}));
          }
          assert(!overlay.hidden, "Um clique dentro do diálogo fechou o detalhe do Reviewer");
          overlay.dispatchEvent(new MouseEvent("click", {bubbles: true}));
          assert(overlay.hidden, "Um clique no fundo não fechou o detalhe do Reviewer");
          assert(document.activeElement === reviewer,
                 "Um clique no fundo não devolveu o foco ao Reviewer");
        }
      } else {
        assert(document.getElementById("aoMetricWorkers").textContent.includes("0 / 10"),
               "Um agente parado foi mostrado como ativo");
        assert(document.getElementById("aoTasksList").textContent.includes("Sem tarefas em aberto"),
               "O estado vazio de tarefas não foi apresentado");
      }
      var buttons = Array.from(document.querySelectorAll(".ao-pixel-tools button"));
      assert(["Custos", "Repositórios", "Máquinas", "Definições"].every(label =>
        buttons.some(button => button.textContent.includes(label))), "Faltam atalhos operacionais do painel base");
    } catch (error) { errors.push(String(error)); }
    var result = errors.length ? "FAIL: " + errors.join(" | ") : "PASS";
    document.documentElement.setAttribute("data-ao-smoke", result);
    var report = new XMLHttpRequest();
    report.open("GET", "/__ao_smoke_result?value=" + encodeURIComponent(result), false);
    report.send(null);
  }
  // Frames arrive irregularly under virtual time: poll for a change instead
  // of trusting fixed delays.
  function sampleMotion() {
    var cv = document.getElementById("cv");
    if (!cv || !cv.width) { verify(null); return; }
    var first = rasterHash(cv), motion = {moving: [first]}, t0 = Date.now();
    (function waitMove() {
      var h = rasterHash(cv);
      if (h !== first || Date.now() - t0 >= 3000) {
        motion.moving.push(h);
        window.AO.pixelMotion = false;
        // Pairs of consecutive slow redraws, 10 s of clock apart. Two pairs:
        // the wall-clock minute shown on the board may tick during one.
        motion.still = [];
        clockOffset += 20000;
        function nextDraw(done) {
          var n = window.__aoDraws, started = Date.now();
          (function wait() {
            if (window.__aoDraws > n || Date.now() - started > 4000) done(window.__aoDraws > n);
            else setTimeout(wait, 50);
          })();
        }
        function pair(left) {
          nextDraw(function (firstDrew) {
            var a = firstDrew ? rasterHash(cv) : "no-first-redraw";
            clockOffset += 10000;
            nextDraw(function (drew) {
              motion.still.push([a, drew ? rasterHash(cv) : "no-redraw"]);
              if (left > 1) pair(left - 1);
              else { window.AO.pixelMotion = true; phoneCheck(function (phone) { verify(motion, phone); }); }
            });
          });
        }
        pair(2);
      } else setTimeout(waitMove, 100);
    })();
  }
  var started = Date.now();
  (function waitForDashboard() {
    var ready = document.getElementById("aoControlRoom") &&
      document.getElementById("aoMetricWorkers") &&
      document.querySelector(".ao-office > #cv") &&
      canvasPainted(document.getElementById("cv")) &&
      document.getElementById("aoMetricWorkers").textContent.trim() !== "—";
    if (ready || Date.now() - started >= 3500) sampleMotion();
    else setTimeout(waitForDashboard, 50);
  })();
})();
</script>
"""
            state_json = json.dumps(self.state).replace("<", "\\u003c")
            bootstrap = ("<script>window.__AO_SMOKE_ACTIVE__=" + json.dumps(bool(self.state.get("q")))
                         + ";window.__AO_SMOKE_MOBILE__=" + json.dumps(self.expected_mobile)
                         + ";window.AO.apply(" + state_json + ");</script>")
            html = html.replace("</body>", bootstrap + probe + "</body>")
            payload = html.encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return
        if self.path == "/api/state":
            data = json.dumps(self.state).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            return self.wfile.write(data)
        if urlsplit(self.path).path == "/__ao_smoke_result":
            self.server.smoke_results.append(parse_qs(urlsplit(self.path).query).get("value", [""])[0])
            self.send_response(204)
            self.end_headers()
            return
        if self.path.startswith("/api/"):
            self.send_error(404, "Synthetic smoke server does not implement this endpoint")
            return
        super().do_GET()

    def log_message(self, *args):
        pass


def choose_browser() -> str:
    for value in (os.environ.get("CHROME_BIN"), "chromium", "chromium-browser",
                  "google-chrome", "google-chrome-stable", "chrome"):
        if value:
            path = shutil.which(value) or (value if Path(value).is_file() else None)
            if path:
                return str(path)
    raise RuntimeError("Chrome/Chromium não está instalado neste ambiente.")


MAX_PNG_BYTES = 32 * 1024 * 1024
MAX_RASTER_BYTES = 64 * 1024 * 1024


def validate_png(image: Path, expected_size: tuple[int, int]) -> None:
    """Validate bounded Chromium RGB/RGBA screenshot evidence, including raster data."""
    with image.open("rb") as stream:
        data = stream.read(MAX_PNG_BYTES + 1)
    if len(data) > MAX_PNG_BYTES:
        raise AssertionError("Screenshot PNG exceeds size limit")
    if not data.startswith(b"\x89PNG\r\n\x1a\n"):
        raise AssertionError("Invalid screenshot PNG signature")
    offset = 8
    compressed = []
    data_closed = False
    stride = height = 0
    while offset + 12 <= len(data):
        length, kind = struct.unpack_from(">I4s", data, offset)
        end = offset + 12 + length
        if end > len(data):
            break
        payload = data[offset + 8:end - 4]
        checksum = struct.unpack_from(">I", data, end - 4)[0]
        if zlib.crc32(kind + payload) != checksum:
            raise AssertionError("Invalid screenshot PNG checksum")
        if offset == 8:
            if kind != b"IHDR" or length != 13:
                raise AssertionError("Invalid screenshot PNG header")
            width, height, depth, color, compression, filtering, interlace = struct.unpack(">IIBBBBB", payload)
            if (not width or not height or depth != 8 or color not in (2, 6)
                    or compression or filtering or interlace):
                raise AssertionError("Unsupported screenshot PNG raster")
            if (width, height) != expected_size:
                raise AssertionError("Screenshot PNG dimensions differ from requested viewport")
            stride = 1 + width * (3 if color == 2 else 4)
            if stride * height > MAX_RASTER_BYTES:
                raise AssertionError("Screenshot raster exceeds size limit")
        elif kind == b"IHDR":
            raise AssertionError("Duplicate screenshot PNG header")
        if kind == b"IDAT":
            if data_closed:
                raise AssertionError("Nonconsecutive screenshot PNG data")
            compressed.append(payload)
        elif compressed:
            data_closed = True
        if kind == b"IEND":
            if length == 0 and compressed and end == len(data):
                expected = stride * height
                decoder = zlib.decompressobj()
                try:
                    raster = decoder.decompress(b"".join(compressed), expected + 1)
                except zlib.error as error:
                    raise AssertionError("Invalid screenshot PNG compression") from error
                if (len(raster) != expected or not decoder.eof or decoder.unused_data
                        or decoder.unconsumed_tail or any(raster[i] > 4 for i in range(0, expected, stride))):
                    raise AssertionError("Invalid screenshot PNG scanlines")
                return
            break
        offset = end
    raise AssertionError("Incomplete screenshot PNG")


def capture_screenshot(browser: str, url: str, image: Path, viewport: str) -> None:
    if not re.fullmatch(r"[1-9][0-9]{0,4},[1-9][0-9]{0,4}", viewport):
        raise AssertionError("Invalid screenshot viewport")
    width, height = map(int, viewport.split(","))
    if (1 + width * 3) * height > MAX_RASTER_BYTES:
        raise AssertionError("Screenshot viewport exceeds raster limit")
    image.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="apollo-browser-shot-") as profile, \
         tempfile.TemporaryDirectory(prefix=".apollo-capture-", dir=image.parent) as output:
        fresh = Path(output) / "capture.png"
        command = [browser, "--headless=new", "--no-sandbox", "--disable-gpu",
                   "--disable-dev-shm-usage", "--disable-background-networking",
                   "--no-first-run", "--no-default-browser-check", f"--user-data-dir={profile}",
                   "--virtual-time-budget=1500", f"--window-size={viewport}",
                   f"--screenshot={fresh}", url]
        result = subprocess.run(command, capture_output=True, text=True, timeout=45)
        if result.returncode != 0 or not fresh.is_file():
            raise AssertionError("Captura Chromium falhou: " + result.stderr[-1800:])
        validate_png(fresh, (width, height))
        os.replace(fresh, image)
    print(f"Screenshot: {image} ({viewport})")


def validate_smoke_result(dom: str, reports: list[str]) -> None:
    """Require one DOM verdict corroborated by the current loopback server."""
    smoke = re.findall(r'data-ao-smoke="([^"]+)"', dom)
    if smoke != ["PASS"] or reports != ["PASS"]:
        raise AssertionError("Verificação da interface falhou: " +
                             (smoke[0] if smoke and smoke[0] != "PASS" else
                              "veredicto ausente, duplicado ou divergente"))


def run_case(browser: str, active: bool, screenshot: Path | None = None,
             viewport: str = "1366,768", query: str = "", modern: bool = True,
             telemetry: str = "", codex: dict | None = None) -> None:
    Handler.state = fixture(active, telemetry, codex)
    Handler.expected_mobile = int(viewport.split(",")[0]) <= 600
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.smoke_results = []
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    suffix = query or ("?ui=modern" if modern else (
        "?pixel_telemetry=" + telemetry if telemetry else ""
    ))
    url = f"http://127.0.0.1:{server.server_port}/" + suffix
    try:
        with tempfile.TemporaryDirectory(prefix="apollo-browser-") as profile:
            command = [browser, "--headless=new", "--no-sandbox", "--disable-gpu",
                       "--disable-dev-shm-usage", "--disable-background-networking",
                       "--no-first-run", "--no-default-browser-check", "--enable-logging=stderr",
                       "--disable-renderer-backgrounding", "--disable-background-timer-throttling",
                       "--disable-backgrounding-occluded-windows",
                       f"--user-data-dir={profile}", "--virtual-time-budget=26000",
                       f"--window-size={viewport}", "--dump-dom", url]
            result = subprocess.run(command, capture_output=True, text=True, timeout=45)
            if result.returncode != 0:
                raise AssertionError("Chromium falhou: " + result.stderr[-1800:])
            console_errors = [line for line in result.stderr.splitlines()
                              if "[ERROR:CONSOLE]" in line or "Uncaught " in line]
            if console_errors:
                raise AssertionError("Erros de JavaScript no Chromium: " + " | ".join(console_errors[-8:]))
            dom = result.stdout
            validate_smoke_result(dom, server.smoke_results)
            for role in ROLES:
                if f'data-role="{role}"' not in dom:
                    raise AssertionError("Posto em falta: " + role)
            if active and "Qwen3 8B" not in dom:
                raise AssertionError("O modelo local Qwen3 8B não aparece no painel TDD.")
            if 'id="aoTaskFilter"' not in dom or 'id="aoRepoFilter"' not in dom:
                raise AssertionError("Os filtros de tarefas e projetos não estão no DOM.")
            label = "Fixer ativo" if active else "agentes em repouso"
            print(f"PASS: Chromium {viewport} validou canvas, navegação e estado de {label}.")
        if active and screenshot:
            capture_screenshot(browser, url, screenshot, viewport)
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def main() -> int:
    from private_dashboard_smoke import run_settings

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screenshot", type=Path, help="Optional desktop screenshot path")
    parser.add_argument("--mobile-screenshot", type=Path, help="Optional mobile screenshot path")
    args = parser.parse_args()
    for file in ("index.html", "o.js", "control-room.js", "pixel-dashboard.css"):
        if not (UI_DIR / file).is_file():
            raise RuntimeError("Ficheiro da interface em falta: " + file)
    browser = choose_browser()
    print("Browser:", browser)
    run_case(browser, active=False, viewport="1366,768")
    run_case(browser, active=True, screenshot=args.screenshot, viewport="1656,1146")
    run_case(browser, active=False, viewport="390,844")
    run_case(browser, active=True, screenshot=args.mobile_screenshot, viewport="390,844")
    for width in (1366, 390):
        run_settings(browser, UI_DIR, fixture(False), width)
    print("PASS: módulos, filtros, pipeline staged, produtividade e recursos.")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (AssertionError, RuntimeError, subprocess.TimeoutExpired) as exc:
        print("FAIL:", exc, file=sys.stderr)
        sys.exit(1)
