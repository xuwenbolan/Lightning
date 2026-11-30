// The Devices page became Devices & People (pages/people/). The route keeps its name
// ("devices"), so `lightning://navigate` and ⌘4 still land here.
export { PeoplePage as DevicesPage } from "./people/PeoplePage";
export {
  INITIAL_PEOPLE_VIEW as INITIAL_DEVICES_VIEW,
  type PeopleView as DevicesView,
} from "./people/view";
