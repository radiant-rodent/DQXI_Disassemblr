---
lane: editor
---
Shared backend section of docs/EDITOR_LEVEL_EVENTS_PLAN.md. tools/level_events.py: project/events/<level>.json -> Squirrel hooked into OnBeginScene / OnBattleEnd / TrgRCommand / TrgMapJumpEvent, guarded by GetLevelMapID, merging all levels sharing the area script, on top of build/event_edits/<area>.nut; compile via tools/script_build.py. Acceptance: talk trigger, battle, flag, hide and exit rules behave as authored in the emulator.

Ground rules: docs/EDITOR_HANDOFF_2026-11-23.md (measured emulator proof, build/test_mod only, never the user mod/ or AzaharPlus folder, readable names first). Report what is proven vs only built.
