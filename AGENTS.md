# Repository Guidelines

This directory has no source files or Git history at the time of writing. Use this guide when adding the initial project files and update it as conventions are established.

## Project Structure

Document the source, test, and asset locations in this guide once they exist. When adding a module, follow the layout of related code. Keep changes focused on the modules that implement the behavior you are changing.

## Build, Test, and Development

When the project adds a build manifest or scripts, record the exact commands for installing dependencies, building, running locally, and running tests. Include any prerequisites that a clean checkout needs. Run the relevant checks before submitting changes and report which commands you ran.

## Coding Style and Testing

Match the indentation and naming of nearby code and use the project's formatter or linter once configured. Put tests alongside related tests and follow their naming pattern. For bug fixes, add a regression test when practical. Use disposable data for tests that need a database.

## Commits and Pull Requests

Use a short, imperative commit subject. Follow the repository's history once a convention is established. In a pull request, describe what changed, why it changed, and how you verified it. Link a related issue when one exists. Include screenshots for visible UI changes when they help reviewers understand the result.