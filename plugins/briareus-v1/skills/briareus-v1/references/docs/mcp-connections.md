# Подключение MCP Briareus V1

Каждый MCP подключается отдельно. Названия и английские описания ниже можно
копировать в форму подключения своего MCP-клиента без изменений. Они не зависят
от расположения ноды или способа её развёртывания.


## Транспорт и авторизация

Gateway реализован на Rust; подключение каждого Hand остаётся отдельным
Streamable HTTP MCP с OAuth внешнего провайдера. Используйте адрес,
опубликованный панелью выбранной ноды, и существующую учётную запись с её
ролью. Переезд Gateway не требует новых регистраций OAuth или смены
credentials. Действующие авторизованные подключения сохраняются; временные
тестовые подключения не являются частью production-каталога.

Gateway публикует защищённые OAuth resource metadata и MCP serverInfo.
Список инструментов, их схемы и описания принадлежат конкретному Hand.
Установленные Skills и серверные MCP Resources — отдельные поверхности,
а не поля карточки подключения. См. [Gateway](services/gateway.md) и
[Git/worktree](operations/git-and-worktrees.md).

## Где взять картинки

Готовые картинки находятся в [assets/brand/services](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services).
В таблице у каждого MCP есть ссылка на его PNG. Откройте ссылку и скачайте
исходный файл: на GitHub используйте **Download raw file**. Затем загрузите этот
PNG в поле логотипа при добавлении MCP. Не используйте скриншот или исходник из
`sources/`: PNG уже содержит полную оригинальную рамку Briareus, поджатую к краям, и сплошной тёмный фон, имеет строго 256×256 пикселей и укладывается в 10 000 байт.
SVG рядом с PNG предназначен для использования там, где поддерживается вектор.

## Названия, описания, адреса и логотипы

| Название | Description (English) | MCP Server URL (Tambov) | Картинка PNG |
| --- | --- | --- | --- |
| Briareus V1 / Playwright | Automate browser interactions, navigate pages, inspect content, and capture screenshots with Playwright. | `https://briareus.tmb.koba.nexus/web/playwright/mcp` | [playwright.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/playwright.png) |
| Briareus V1 / Appium | Control approved Android emulators and iOS simulators (virtual devices) with Rust and Appium WebDriver: inspect UI, interact with elements, capture screenshots, and manage sessions. | `https://briareus.tmb.koba.nexus/virtualization/appium/mcp` | [appium.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/appium.png) |
| Briareus V1 / Server | Work with workspace files, execute terminal commands, and manage background jobs. | `https://briareus.tmb.koba.nexus/infrastructure/server/mcp` | [server.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/server.png) |
| Briareus V1 / GitHub | Work with GitHub repositories, branches, commits, issues, and pull requests. | `https://briareus.tmb.koba.nexus/svc/github/mcp` | [github.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/github.png) |
| Briareus V1 / GitLab | Work with GitLab projects, repositories, merge requests, and pipelines. | `https://briareus.tmb.koba.nexus/svc/gitlab/mcp` | [gitlab.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/gitlab.png) |
| Briareus V1 / SigNoz | Inspect application logs, traces, and metrics through SigNoz. | `https://briareus.tmb.koba.nexus/observability/signoz/mcp` | [signoz.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/signoz.png) |
| Briareus V1 / Grafana | Inspect Grafana dashboards, datasources, metrics, logs, traces and alert rules, and perform authorized configuration changes. | `https://briareus.tmb.koba.nexus/observability/grafana/mcp` | [grafana.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/grafana.png) |
| Briareus V1 / WayLane | Inspect WayLane nodes, core assignments and subscription access, check approved test feeds and perform authorized node changes. | `https://briareus.tmb.koba.nexus/infrastructure/waylane/mcp` | [waylane.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/waylane.png) |
| Briareus V1 / Coolify | Inspect Coolify applications and redacted runtime logs, confirm scoped variable reads, and request authorized deployment or restart actions. | `https://briareus.tmb.koba.nexus/infrastructure/coolify/mcp` | [coolify.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/coolify.png) |
| Briareus V1 / Skills Manager | Discover and read approved agent workflows, mandatory policies, and versioned supporting files. | `https://briareus.tmb.koba.nexus/knowledge/skills-manager/mcp` | [skills-manager.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/skills-manager.png) |
| Briareus V1 / Serena | Navigate and refactor code with semantic tools across projects in the shared Server workspace. | `https://briareus.tmb.koba.nexus/server/serena/mcp` | [serena.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/serena.png) |
| Briareus V1 / radare2 | Inspect executable files, machine instructions, and program structure with radare2 tools in the shared Server workspace. | `https://briareus.tmb.koba.nexus/analysis/radare2/mcp` | [radare2.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/radare2.png) |
| Briareus V1 / Analyzer-R | Inspect program modules, machine instructions, control flow, and dependencies through a unified analysis interface. | `https://briareus.tmb.koba.nexus/analysis/analysis-r/mcp` | [analysis-r.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/analysis-r.png) |
| Briareus V1 / Ghidra | Inspect programs, generate C pseudocode, and manage program analysis projects with Ghidra. | `https://briareus.tmb.koba.nexus/analysis/ghidra/mcp` | [ghidra.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/ghidra.png) |
| Briareus V1 / Analyzer-G | Inspect program modules, generate C pseudocode, and recover behavior contracts through a unified analysis interface. | `https://briareus.tmb.koba.nexus/analysis/analysis-g/mcp` | [analysis-g.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/analysis-g.png) |

В таблице приведены канонические URL ноды Tambov. Для другой ноды заменяйте
только HTTPS-origin, проверив адрес в разделе подключения Control Panel.
Наличие строки в каталоге не гарантирует, что Hand развёрнут и доступен.
Все подключения используют OAuth; для Tambov issuer — `https://auth.koba.nexus`.

## Виртуализация и эмуляция — Appium в ChatGPT

Категория «Виртуализация и эмуляция» предназначена для сред, в которых
выполняются эмуляция устройств, виртуальные машины, тяжёлые сборки,
тестирование и проверки. В ней могут находиться **разные самостоятельные MCP
сервисы**, когда их возможности действительно реализованы и опубликованы.
**Appium сейчас управляет только утверждёнными Android-эмуляторами и
симуляторами iOS**. Он не создаёт виртуальные машины и не запускает сборки.
Используйте технический путь `/virtualization/appium/mcp`; это один
канонический маршрут Appium без параллельных алиасов.

| Поле | Значение для Tambov |
| --- | --- |
| Name | `Briareus V1 / Appium` |
| Description (English; вставляйте без изменений) | Control approved Android emulators and iOS simulators (virtual devices) with Rust and Appium WebDriver: inspect UI, interact with elements, capture screenshots, and manage sessions. |
| MCP Server URL | `https://briareus.tmb.koba.nexus/virtualization/appium/mcp` |
| Transport | Streamable HTTP |
| Authentication | OAuth (через существующий доступ к ноде) |
| OAuth issuer | `https://auth.koba.nexus` |
| OAuth protected-resource metadata | `https://briareus.tmb.koba.nexus/.well-known/oauth-protected-resource/virtualization/appium/mcp` |
| PNG для поля Icon | [appium.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/appium.png) (256×256, 9 662 байт) |
| SVG для векторных интерфейсов | [appium.svg](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/appium.svg) |

PNG — официальный цветной знак Appium в рамке Briareus, SHA-256
`dc129eaed3fd8cd19c1be3018867b653f074b133f006cccc8820eda7c1abf61b`.
В ChatGPT загружается именно PNG, а не SVG. Не вставляйте служебные
секреты или WebDriver URL в поля карточки подключения.

Добавление новых профилей выполняется через раздел **Виртуализация и эмуляция → Appium** в Control Panel. Изменения сохраняются в базе самого Hand и вступают в силу без перезапуска, после чего агент повторно вызывает `list_mobile_profiles`.

**Что доступно (виртуальные устройства):** `list_mobile_profiles` перечисляет разрешённые оператором
профили; `create_mobile_session` и `close_mobile_session` управляют жизненным
циклом, `get_mobile_ui` читает UI XML, `get_mobile_screenshot` получает PNG,
`find_mobile_element` и `tap_mobile_element` находят и нажимают элементы,
`mobile_back` выполняет Back. Сервис не предоставляет произвольный запуск
приложений, исполнение команд на хосте, установку драйверов или смену
Appium Server URL из вызова агента. После создания сессии агент использует
выданный Hand `lease_id`; аренда защищена OAuth-доступом к ноде, но **не**
привязана к отдельному пользователю. Не передавайте аренду между операторами.

**Проверка подключения:** пройдите OAuth, убедитесь, что клиент получил
8 инструментов, затем выполните безопасный `list_mobile_profiles`.
Появление формы OAuth или статус Healthy в Coolify ещё не доказывают
авторизованный вызов из ChatGPT. По состоянию на 8 декабря 2026 года
Rust Hand на Tambov и реальный Android AVD прошли приватную MCP-приёмку;
проверка через авторизованное подключение ChatGPT и iOS Simulator пока
не завершена. Рабочий macOS/Xcode/XCUITest-хост для iOS не подтверждён,
а автоматический запуск Windows Appium после перезагрузки не принят.
Текущие результаты и остающиеся критерии — [задача #558](https://github.com/KobaProduction/Briareus/issues/558)
и [контракт Appium Hand](../services/hands/appium/README.md).

В описаниях анализаторов используются однозначные технические термины:
program analysis, machine instructions, C pseudocode, behavior contracts.
Названия операций и идентификаторы инструментов сохраняются точно.

**SigNoz** — название подключения наблюдаемости. **Analyzer-R** и **Analyzer-G** —
отдельные подключения с унифицированным интерфейсом анализа; **radare2** и
**Ghidra** предоставляют инструменты соответствующих движков напрямую. Выбирайте
нужные подключения по задаче. Телеметрия фронтенда не является отдельным MCP.

## Порядок подключения

1. Войдите в свою панель Briareus и откройте раздел **«Подключение»**.
2. Найдите нужный доступный MCP и скопируйте его адрес из панели. Используйте
   полный адрес выбранного MCP, а не адрес главной страницы панели. Адрес
   индивидуален для вашей ноды; таблица выше содержит адреса Tambov.
3. В своём MCP-клиенте добавьте удалённое подключение. Укажите название и
   английское описание из таблицы, загрузите соответствующий PNG и вставьте
   скопированный адрес. Если клиент предлагает выбор авторизации, используйте OAuth.
4. Запустите подключение и войдите через предложенный сервер авторизации.
   У вашей учётной записи должен быть назначен доступ к выбранной ноде.
   Пароли и служебные токены в название, описание или адрес MCP не добавляются.
5. После возврата в клиент дождитесь получения списка инструментов. Проверьте
   подключение безопасным чтением: списком проектов, вкладок или другим доступным
   инструментом просмотра. Сам факт успешного входа ещё не подтверждает загрузку
   инструментов.
6. Повторите эти действия для остальных нужных MCP. Наличие сервиса в таблице
   не означает, что он включён на каждой ноде: доступность проверяется в панели.

Если клиент требует Client ID или не завершает OAuth, передайте администратору
точный текст ошибки. Регистрация OAuth-клиентов на сервере авторизации — настройка
оператора; пользовательский логотип или описание её не заменяют. Настройки
провайдера описаны в [документации OIDC](oidc.md).

## Skills Manager — раздел знаний

Канонический путь: `/knowledge/skills-manager/mcp`. Раздел **Знания / Knowledge**
объединяет навыки и будущие сервисы работы с контекстом и знаниями. Используйте публичный HTTPS-адрес ноды из панели
и обычный OAuth; прежний путь в категории Development больше не является
каноническим. Доступность проверяйте после развёртывания.
Импорт и утверждение источников принадлежат административному API,
не инструментам агента. См. [контракт Skills Manager](hands/skills.md).

## Server — инфраструктурный MCP

Канонический публичный путь Server после перехода на Rust —
`/infrastructure/server/mcp`. Service ID `server` и внутренний адрес
`http://server-mcp-hand:8000/mcp` остаются прежними. После переключения ноды
обновите URL существующего подключения Server на адрес из панели; старый
публичный путь не сохраняется как отдельный MCP. Авторизация по роли ноды
остаётся прежней, но клиент может потребовать повторное OAuth-подключение.

## Grafana — подключение на Tambov

Для действующей ноды Tambov используйте следующие параметры:

| Поле | Значение |
| --- | --- |
| Name | Briareus V1 / Grafana |
| MCP Server URL | `https://briareus.tmb.koba.nexus/observability/grafana/mcp` |
| Authentication | OAuth |
| OAuth issuer | `https://auth.koba.nexus` |
| Logo | [grafana.png](https://github.com/KobaProduction/Briareus/blob/v1/assets/brand/services/grafana.png) |

Английское описание берите из строки **Briareus V1 / Grafana** в таблице выше.
Адрес подтверждён OAuth resource metadata на Tambov; для других нод используйте
адрес из их панели подключения с путём `/observability/grafana/mcp`. Для
запросов к самой Grafana требуется настроенный аккаунт в Control Panel;
дополнительные группы и операции записи разрешаются там же.

## Serena (дополнительный, сейчас выключенный Hand)

Serena сейчас намеренно остановлена. Этот раздел оставлен как описание будущего
разрешённого подключения, **не как инструкция перезапускать сервис**. Если оператор
разрешит его использование, применяйте следующие правила.


Используйте строку **Briareus V1 / Serena** из таблицы и адрес Serena из раздела
**«Подключение»**. Для работы с исходниками также подключите **Briareus V1 / Server**:
оба сервиса используют общее рабочее пространство.

После авторизации:

Языковые серверы заранее устанавливает оператор через отдельный административный
терминал Server. Агентам общий каталог toolchains доступен для чтения и запуска,
без установки или обновления пакетов. При ошибке отсутствующих инструментов
передайте запрос оператору; [порядок подготовки](../services/hands/serena/README.md#operator-owned-tools)
описан отдельно. Для JavaScript-инструментов используется Bun.

1. Вызовите `list_projects`, чтобы увидеть уже зарегистрированные проекты.
2. Если проект не зарегистрирован, используйте **существующую** папку
   `/workspace/projects/<repository-name>` либо уже созданный Git worktree.
   Не создавайте отдельный клон или каталог по имени агента/задачи.
   Порядок проверки и переиспользования каталогов описан в
   [руководстве V1 по Git/worktree](operations/git-and-worktrees.md).
3. Вызовите `register_project`, передав `project_id` и `folder`. `folder` — путь
   существующей папки относительно рабочего пространства Server; `project_id` —
   стабильное имя проекта из строчных латинских букв, цифр, `_` и `-`, начинающееся
   с буквы и длиной до 63 символов.
4. В вызовах инструментов Serena указывайте этот `project_id`. Для разных проектов
   используются отдельные процессы и настройки; можно работать с несколькими
   проектами в одном MCP-подключении.

`stop_project` останавливает процесс проекта, сохраняя регистрацию и файлы.
`unregister_project` снимает регистрацию, сохраняя исходники. Первый вызов
инструментов проекта может занять больше времени из-за запуска языкового сервера.
