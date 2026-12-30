# Unsupported Java annotations

This original synthetic fixture has two Java `@Given` methods with the same matcher and one matching Gherkin step. Java definition extraction is unsupported: default discovery parses the feature but selects no definition source, warns, and reports no finding. `--require-definitions` returns exit code 2 while retaining the feature census in its JSONL summary.

The summary's completeness fields describe selected supported inputs; they do not establish Java support. A successful default exit is not evidence that either Java annotation was analyzed. The regression also adds JavaScript and Ruby definitions beside the Java file and checks actual duplicate-matcher findings in both definition modes. No JVM execution or Java compilation is claimed.
