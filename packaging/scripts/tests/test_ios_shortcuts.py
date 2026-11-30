"""The pre-made iOS Shortcuts (packaging/ios-shortcuts/build_shortcuts.py) build into property
lists that do what the desktop's bridge expects, and the signed copies the app embeds are
either signed or absent."""

import importlib.util
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import support  # noqa: F401  (puts the scripts on sys.path)

import repo

FOLDER = repo.ROOT / "packaging" / "ios-shortcuts"


def load_builder():
    spec = importlib.util.spec_from_file_location("build_shortcuts", FOLDER / "build_shortcuts.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def identifiers(workflow):
    return [a["WFWorkflowActionIdentifier"].removeprefix("is.workflow.actions.") for a in workflow["WFWorkflowActions"]]


def requests(workflow):
    return [
        a["WFWorkflowActionParameters"]
        for a in workflow["WFWorkflowActions"]
        if a["WFWorkflowActionIdentifier"] == "is.workflow.actions.downloadurl"
    ]


def url_of(request):
    return request["WFURL"]["Value"]["string"]


class IosShortcutsTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        builder = load_builder()
        cls.out = tempfile.TemporaryDirectory()
        cls.built = {}
        for path in builder.build(Path(cls.out.name)):
            with path.open("rb") as f:
                cls.built[path.stem] = plistlib.load(f)

    @classmethod
    def tearDownClass(cls):
        cls.out.cleanup()

    def test_three_shortcuts(self):
        self.assertEqual(set(self.built), {"send-clipboard", "pull-clipboard", "send-files"})

    def test_each_asks_for_the_setup_qr_only_without_a_saved_config(self):
        for name, workflow in self.built.items():
            ids = identifiers(workflow)
            self.assertEqual(ids[0], "documentpicker.open", name)
            self.assertIn("scanbarcode", ids, name)
            self.assertIn("documentpicker.save", ids, name)
            opened = workflow["WFWorkflowActions"][0]["WFWorkflowActionParameters"]
            self.assertFalse(opened["WFFileErrorIfNotFound"])
            # No import questions: the token is never typed in.
            self.assertEqual(workflow["WFWorkflowImportQuestions"], [])

    def test_header_items_are_text_token_strings(self):
        for name, workflow in self.built.items():
            (request,) = requests(workflow)
            for item in request["WFHTTPHeaders"]["Value"]["WFDictionaryFieldValueItems"]:
                self.assertEqual(item["WFItemType"], 0, name)
                self.assertEqual(item["WFKey"]["WFSerializationType"], "WFTextTokenString", name)
                self.assertEqual(item["WFValue"]["WFSerializationType"], "WFTextTokenString", name)

    def test_setup_codes_are_checked_before_saving_and_after_reading(self):
        builder = load_builder()
        pattern = re.compile(builder.SETUP_PATTERN)
        for good in ("1|https://desk-ab12.local:53318", "1|https://x.local:1"):
            self.assertTrue(pattern.search(good), good)
        for bad in (
            "2|https://desk-ab12.local:53318",
            "1|http://desk-ab12.local:53318",
            "1|https://evil.example:53318",
            "1|https://desk.local.evil.example:443",
            "1|https://192.168.1.2:53318",
            "1|https://desk.local:53318/x",
            "1|https://DESK.local:53318",
            "1|https://desk.local:123456",
            "|https://desk.local:53318",
        ):
            self.assertFalse(pattern.search(bad), bad)
        for name, workflow in self.built.items():
            ids = identifiers(workflow)
            matches = [i for i, a in enumerate(ids) if a == "text.match"]
            self.assertEqual(len(matches), 2, name)
            # The scanned code is checked before it is saved; the stored one after reading.
            self.assertLess(matches[0], ids.index("documentpicker.save"), name)
            self.assertGreater(matches[1], ids.index("documentpicker.save"), name)
            self.assertLess(matches[1], ids.index("downloadurl"), name)
            for i in matches:
                params = workflow["WFWorkflowActions"][i]["WFWorkflowActionParameters"]
                self.assertEqual(params["WFMatchTextPattern"], builder.SETUP_PATTERN)

    def test_control_flow_is_balanced(self):
        for name, workflow in self.built.items():
            open_groups = {}
            for action in workflow["WFWorkflowActions"]:
                params = action["WFWorkflowActionParameters"]
                if "GroupingIdentifier" not in params:
                    continue
                group, mode = params["GroupingIdentifier"], params["WFControlFlowMode"]
                if mode == 0:
                    open_groups[group] = True
                elif mode == 2:
                    self.assertTrue(open_groups.pop(group), name)
            self.assertEqual(open_groups, {}, name)

    def test_requests_carry_the_bearer_token_to_the_bridge_api(self):
        expected = {
            "send-clipboard": ("POST", "/api/v1/clipboard"),
            "pull-clipboard": ("GET", "/api/v1/clipboard?format=raw"),
            "send-files": ("POST", "/api/v1/files"),
        }
        for name, workflow in self.built.items():
            (request,) = requests(workflow)
            method, path = expected[name]
            self.assertEqual(request["WFHTTPMethod"], method, name)
            self.assertTrue(url_of(request).endswith(path), name)
            headers = request["WFHTTPHeaders"]["Value"]["WFDictionaryFieldValueItems"]
            auth = [h for h in headers if h["WFKey"]["Value"]["string"] == "Authorization"]
            self.assertEqual(len(auth), 1, name)
            self.assertTrue(auth[0]["WFValue"]["Value"]["string"].startswith("Bearer "), name)

    def test_files_come_from_the_share_sheet_one_request_each_in_field_file(self):
        workflow = self.built["send-files"]
        self.assertEqual(workflow["WFWorkflowTypes"], ["ActionExtension"])
        self.assertIn("WFGenericFileContentItem", workflow["WFWorkflowInputContentItemClasses"])
        self.assertIn("repeat.each", identifiers(workflow))
        (request,) = requests(workflow)
        self.assertEqual(request["WFHTTPBodyType"], "Form")
        form = request["WFFormValues"]
        self.assertEqual(form["WFSerializationType"], "WFDictionaryFieldValue")
        (field,) = form["Value"]["WFDictionaryFieldValueItems"]
        # Exactly what Shortcuts writes for a "File" row of a form body; anything else made
        # `shortcuts sign` crash.
        self.assertEqual(
            field,
            {
                "WFItemType": 5,
                "WFKey": {
                    "Value": {"string": "file", "attachmentsByRange": {}},
                    "WFSerializationType": "WFTextTokenString",
                },
                "WFValue": {
                    "Value": {
                        "Value": {"Type": "Variable", "VariableName": "Repeat Item"},
                        "WFSerializationType": "WFTextTokenAttachment",
                    },
                    "WFSerializationType": "WFTokenAttachmentParameterState",
                },
            },
        )
        for name in ("send-clipboard", "pull-clipboard"):
            self.assertEqual(self.built[name]["WFWorkflowTypes"], [])

    def test_embedded_signed_copies_are_signed_or_empty(self):
        for name in ("send-clipboard", "pull-clipboard", "send-files"):
            data = (FOLDER / "signed" / f"{name}.shortcut").read_bytes()
            self.assertTrue(data == b"" or data.startswith(b"AEA1"), name)



@unittest.skipIf(sys.platform == "win32" or shutil.which("bash") is None, "needs bash")
class SignScriptTest(unittest.TestCase):
    """sign.sh against a fake `shortcuts` tool, in a copy of the folder."""

    def run_sign(self, fake: str):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp) / "ios-shortcuts"
            shutil.copytree(FOLDER, folder, ignore=shutil.ignore_patterns("unsigned", "named"))
            bin_dir = Path(tmp) / "bin"
            bin_dir.mkdir()
            tool = bin_dir / "shortcuts"
            tool.write_text("#!/usr/bin/env bash\n" + fake)
            tool.chmod(0o755)
            before = (folder / "signed" / "send-files.shortcut").read_bytes()
            env = dict(os.environ, PATH=f"{bin_dir}{os.pathsep}{os.environ['PATH']}")
            result = subprocess.run(
                ["bash", str(folder / "sign.sh")], env=env, capture_output=True, text=True
            )
            signed = {p.name: p.read_bytes() for p in (folder / "signed").iterdir()}
            unsigned = sorted(p.name for p in (folder / "unsigned").iterdir())
            self.named = {p.name: p.read_bytes() for p in (folder / "named").iterdir()}
            return result, before, signed, unsigned

    def test_an_empty_or_crashed_signing_leaves_no_empty_signed_file(self):
        # Like the real crash: the file for the form upload is left empty.
        fake = 'out="${@: -1}"\ncase "$*" in *发送文件*) : > "$out"; exit 139;; esac\nprintf AEA1x > "$out"\n'
        result, before, signed, unsigned = self.run_sign(fake)
        self.assertNotIn("发送文件.shortcut", self.named, "no named copy of a failed one")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("send-files", result.stderr)
        self.assertEqual(signed["send-files.shortcut"], before, "left as it was")
        self.assertEqual(signed["send-clipboard.shortcut"], b"AEA1x")
        self.assertFalse([n for n in signed if n.startswith(".")], "no temporary files")
        self.assertIn("send-files.shortcut", unsigned, "the unsigned file is kept")

    def test_a_successful_signing_replaces_all_three(self):
        # Records the file it was asked to sign: Shortcuts names an import after the file.
        fake = 'printf "AEA1%s" "$(basename "${@: -1}" .shortcut)" > "${@: -1}"\n'
        result, _, signed, _ = self.run_sign(fake)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse([n for n in signed if n.startswith(".")], "no temporary files")
        for name, title in (
            ("send-clipboard", "发送剪贴板"),
            ("pull-clipboard", "拉取剪贴板"),
            ("send-files", "发送文件"),
        ):
            # Signed as the file with the Chinese name, kept under both names.
            expected = f"AEA1{title}".encode()
            self.assertEqual(signed[f"{name}.shortcut"], expected)
            self.assertEqual(self.named[f"{title}.shortcut"], expected)


if __name__ == "__main__":
    unittest.main()
