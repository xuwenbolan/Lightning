"""The pre-made iOS Shortcuts (packaging/ios-shortcuts/build_shortcuts.py) build into property
lists that do what the desktop's bridge expects, and the signed copies the app embeds are
either signed or absent."""

import importlib.util
import plistlib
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
        (field,) = request["WFFormValues"]["Value"]["WFDictionaryFieldValueItems"]
        self.assertEqual(field["WFKey"]["Value"]["string"], "file")
        self.assertEqual(field["WFItemType"], 5)
        for name in ("send-clipboard", "pull-clipboard"):
            self.assertEqual(self.built[name]["WFWorkflowTypes"], [])

    def test_embedded_signed_copies_are_signed_or_empty(self):
        for name in ("send-clipboard", "pull-clipboard", "send-files"):
            data = (FOLDER / "signed" / f"{name}.shortcut").read_bytes()
            self.assertTrue(data == b"" or data.startswith(b"AEA1"), name)


if __name__ == "__main__":
    unittest.main()
