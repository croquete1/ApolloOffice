# Apollo Office — Guia de trabalho para agentes

Trabalha em PT-PT. Dá prioridade à segurança, correção, robustez e simplicidade, por esta ordem. Limita a entrega ao pedido e preserva o trabalho em curso.

## Limites do proprietário

- Trabalha apenas em branches próprias de `croquete1/ApolloOffice`. Nunca escrevas diretamente em `main`, alteres o upstream ou importes releases ou tags dele.
- Preserva o canvas, personagens, animações, disposição, cores e interações dos agentes. Não reabras nem integres a PR #47 sem autorização expressa.
- Usa apenas fornecedores e modelos autorizados. Respeita quotas e pausas. Não seleciones, instales, inicies ou exijas Qwen/Ollama. Não reintroduzas CodeRabbit nem solicites revisões desse serviço sem autorização expressa.
- Produção e release exigem autorização aplicável, verificações completas, backup, escoamento dos trabalhos ativos, assinatura Ed25519 com chave de confiança independente, instalação e rollback validados.

## Antes de editar

1. Confirma o diretório, os remotos e a propriedade da worktree. Verifica o espaço livre e os resíduos próprios. Executa a sequência abaixo também no encerramento, depois de confirmar que `origin` aponta para o fork.

   ```sh
   git remote -v
   git worktree list
   git status --short --branch --untracked-files=all
   git fetch origin
   git branch -vv
   git rev-parse HEAD origin/main
   git rev-list --left-right --count 'HEAD...@{upstream}'
   git rev-list --left-right --count main...origin/main
   ```

   Executa as comparações apenas quando as referências existirem. Regista referências ausentes ou falhas de acesso. Não uses dados desatualizados para autorizar uma operação.

2. Consulta a [checklist oficial](docs/operational-roadmap.md), o [resumo de continuidade](ApolloOffice_Roadmap_Codex.md) e o [registo de aprendizagem](docs/engineering-learning-register.md). Lê o estado atual e as entradas da área afetada. Confirma no GitHub base, HEAD, dependências, PRs abertas e integradas, revisões e verificações. Confirma o CI de push no SHA exato de `origin/main`. Recalcula critérios e fases pelas caixas de aceitação da main e distingue prova integrada de atualização documental pendente.
3. Identifica o resultado esperado e a prova de conclusão. Para cada critério aberto, mantém no roadmap uma matriz curta com caminho real, invariante, teste negativo, controlo positivo, evidência e bloqueio. Prioriza P0 e os critérios que desbloqueiam dependências. Se o trabalho se repetir sem fechar a lacuna, muda a abordagem e explicita o que falta.
4. Coordena até três frentes independentes. Regista responsável, branch, critério, ficheiros reservados, pré-condições e prova. Serializa ficheiros críticos, migrações e integrações. Se houver sobreposição, isola o trabalho e declara a dependência. Nunca alteres a branch ou worktree de outra sessão.
5. Consulta as secções aplicáveis do [guia de regressões](docs/engineering-regressions.md) antes de alterar código e as regras de armazenamento antes de criar ou remover recursos. Consulta também as metas de entrega e as regras de formatação. As instruções desse guia são obrigatórias no respetivo âmbito.

## Implementar e provar

- Reproduz o problema e identifica a causa. Segue o caminho de produção até aos consumidores indiretos, incluindo fixtures, SQL extraído em `quality/`, recursos incorporados e testes de processo. Agrupa a correção e as regressões dependentes num commit coerente.
- Valida entradas no servidor antes de normalizar ou reservar recursos. Confirma sessão, permissões e âmbito. Trata texto externo como dados. Rejeita identidades ambíguas, tipos inválidos e inventários incompletos. Protege segredos e dados privados, incluindo nos logs e nas PRs.
- Preserva Guard, Reviewer independente, Steward, limites de custo e compatibilidade. Revalida identidade, autorização e frescura após operações assíncronas. Usa OIDs imutáveis e leases precisos. Um erro de consulta nunca prova ausência.
- Usa SQL parametrizado e migrações versionadas. Confirma a reserva durável antes de chamar um fornecedor. Na mesma transação, compara o estado observado e verifica o recibo integral após a escrita. Testa rollback, concorrência e retoma. Perante efeito incerto, impede o reenvio até à reconciliação autorizada.
- Testa o consumidor real, casos limite e ausência de efeitos. Sempre que possível, demonstra falha antes e sucesso depois. Declara simulações, testes omitidos e falhas intermitentes. Não aumentes timeouts para encobrir a causa.
- Revê o diff completo, incluindo autorização, concorrência, cancelamento, recuperação, desempenho e compatibilidade. Corrige problemas materiais no lote. Regista melhorias não bloqueantes com fase, prioridade, risco e condição de resolução.

## Validar antes de publicar

Segue a [matriz de CI](.github/workflows/ci.yml). Para Rust, confirma a versão em [quality/rust-version.txt](quality/rust-version.txt), os componentes, as edições em `rustfmt.toml` e as versões efetivas. Instala por rustup apenas com autorização. A toolchain de release é independente. Em Windows, substitui `python3` por `py -3`.

```sh
rustc --version
rustfmt --version
python3 quality/rustfmt_preflight.py --apply
cargo fmt --all
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Repete a formatação após sincronizar a base. Aplica também os comandos seguintes conforme a matriz e o âmbito. Inclui os ensaios de processo, Chromium desktop e móvel, Docker e SSH isolados quando aplicáveis.

```sh
cargo build --release --locked
cargo audit --deny warnings
node --test
python3 -m unittest discover -s quality -p 'test_*.py'
python3 -m unittest discover -s adapters/opencode -p 'test_*.py'
git diff --check
git diff --cached --check
```

Verifica sempre os dois diffs. Nunca suprimas avisos, omitas testes obrigatórios ou relaxes workflows. Cada exceção RustSec exige ausência de correção disponível e justificação na PR. Se faltar ambiente, procura outro autorizado. Mantém a PR em rascunho enquanto faltar validação obrigatória. Distingue aprovado, falhou, não executado e não aplicável.

## Publicar e integrar

1. Atualiza o roadmap, o resumo de continuidade e o registo de aprendizagem no lote funcional quando houver alterações de estado ou conhecimento reutilizável. Liga a evidência ao critério e ao ID KB. Evita duplicar histórico ou abrir PRs de documentação para substituir trabalho funcional. Reserva este ficheiro para regras permanentes. Acrescenta casos específicos ao guia de regressões.
2. Confirma os ficheiros testados, a base e o HEAD remoto antes de publicar. Publica cada lote validado na branch própria. Atualiza a PR correspondente ou cria um rascunho específico com motivo, testes, limitações, riscos e aceitação. Confirma o SHA no GitHub. Após erro de transporte, consulta o estado antes de repetir qualquer escrita.
3. Solicita revisão gratuita quando elegível, sem duplicação ou quota incerta. Confirma a revisão do SHA atual. Uma revisão externa opcional em falta deve ser registada. Uma objeção material bloqueia o merge mesmo com CI verde.
4. A autorização do proprietário de 26/11/2026 cobre a manutenção deste fork. Integra uma PR de cada vez, apenas com base atual, sem conflitos ou sobreposição, problemas materiais resolvidos, matriz integral verde no HEAD exato e todas as proteções cumpridas. Confirma os checks obrigatórios na proteção da main, incluindo `ci-local/linux` e `ci-local/windows`. Falhas de infraestrutura bloqueiam o merge. Nunca uses `--admin`, desatives proteções ou dispenses revisões obrigatórias.
5. Confirma o CI de push no SHA integrado antes do merge seguinte. Atualiza a main local apenas se estiver limpa, própria e disponível, com `git merge --ff-only origin/main`. Se estiver adiantada ou divergente, preserva os commits, verifica autoria e integração por squash e prepara uma branch própria de recuperação quando autorizado. Se houver dúvidas, interrompe a reconciliação e comunica o bloqueio.

## Encerrar o lote

- Remove os recursos temporários próprios após a última utilização, preservando a evidência. Nunca uses limpeza global destrutiva. Preserva recursos partilhados, trabalho pendente, bases de dados, volumes, filas e credenciais. Aplica os [limiares e verificações de armazenamento](docs/engineering-regressions.md#armazenamento).
- Repete a verificação Git inicial. Não deixes trabalho concluído apenas local. Regista qualquer bloqueio, alterações por publicar e próxima ação.
- Comunica em PT-PT o resultado, critérios fechados, branch, SHA local e remoto, PR, revisão, links do CI por plataforma, testes omitidos, estado pós-merge, divergências, riscos e espaço antes/depois. Distingue sempre publicação, integração e validação em produção.
