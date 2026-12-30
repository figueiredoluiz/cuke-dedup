import io.cucumber.java.en.Given;

public final class StoneSteps {
    @Given("I count {int} teal stones")
    public void first(int count) { System.out.println(count); }

    @Given("I count {int} teal stones")
    public void second(int count) { System.out.println(count + 1); }
}
