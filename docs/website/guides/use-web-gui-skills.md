---
title: "Web GUI: Templates, skills, and jobs"
summary: Create an agent from a template and track skill installation jobs.
order: 173
---

# Web GUI: Templates, skills, and jobs

Start with a template, then install or update skills in the Skill Library. Check the job status before retrying an installation.

Back to [Use the Web GUI](./use-web-gui.md).

## Agent Templates

Browse, install, and create agents from templates directly in the Web GUI.
Agent Templates is available as a tab under **Settings → Library**, from the
**Settings** menu at the bottom of the left sidebar, or directly at `/templates`:

- **Template catalog** — Browse installed templates with display name,
  description, and source information (local, remote URL, or synced source).
- **Create Agent** — Click a template to open the Create Agent dialog
  pre-filled with the template selector. The agent is initialized with the
  template's role contract and pre-installed skills. The **Execution driver**
  field defaults to **Automatic (template or Native)**, which follows the
  template and falls back to Native when no driver is set. Choose **Native** to
  force Holon's native driver, or **ACP** to select a harness profile and an
  optional ACP model ID. For ACP, the runtime reports the built-in profile
  choices and marks its configured default; it does not check whether the
  harness is installed or authenticated.
- **Remote sources** — View and manage configured remote template sources
  (GitHub repositories). The daemon syncs templates from these sources at
  startup.
- **Template detail** — Click a template to view its full metadata including
  the template manifest, pre-installed skills, and source provenance.

For CLI-based template management, see
[Agent Templates reference](../reference/agent-templates.md).

## Skill Management

Manage the Skill Library and agent skills from the browser:

- **Library catalog** — Browse all skills registered in the local Skill
  Library with name, description, and source information.
- **Add skill** — Import a skill from a local path, remote URL, or
  GitHub `uses` shorthand.
- **Remove skill** — Remove a skill from the library.
- **Enable/disable** — Enable or disable individual skills per agent
  with a toggle. View which skills are active for each agent.
- **Skill detail** — Click a skill to view its full metadata including
  scope, source root, and discovery path.

The Skill Management page is available as a tab under **Settings → Library**,
from the **Settings** menu at the bottom of the left sidebar, or directly at
`/skills`.

Skill installation through the Web GUI is **non-blocking** — when you
add a skill via the browser, the install runs as a background job (see
[Job API](#job-monitoring)). A progress indicator shows the current
status, and the job state persists in localStorage so you can track it
across page reloads.

The Skills page also supports **updating** installed skills. A skill that
has a newer version published in its remote source shows an update button.
Clicking it queues a catalog update job that fetches the latest version.
Success and error feedback appears inline after the job completes, and
update jobs run as background tasks (see [Job API](#job-monitoring)).
Skill catalog updates also run as jobs, with progress tracked in the job
list.

For CLI-based skill management, see [Use skills](use-skills.md).

## Job Monitoring

Long-running operations such as skill installation run as tracked jobs
instead of blocking the request:

- **Inline progress** — the Skills page shows a progress indicator for the
  running job, with success or error feedback when it finishes.
- **Job status** — API clients can check `/api/jobs/{job_id}` for progress and
  errors.
